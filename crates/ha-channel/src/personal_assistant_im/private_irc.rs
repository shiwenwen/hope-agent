//! Dedicated IRCv3 private session. Only for TLS networks enforcing registered
//! nicknames. The operator must reserve both nicks for the matching accounts.
//! Also verify each command's server-issued account-tag and re-check the
//! recipient with WHOIS before each send. Never JOIN or send to a channel.
use super::live::{irc_identity, Job, Live};
use super::private::{bounded, direct, input, timestamp};
use super::{AssistantImError, PrivateInbox};
use crate::channel::irc::protocol::{extract_nick, parse_irc_line, IrcMessage};
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use ha_core::personal_assistant_im::{DirectInput, ImPlatform, DIRECT_ACTIVATE_COMMAND};
use ha_core::security::ssrf::{check_url, resolve_checked_destination, SsrfPolicy};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{timeout, Instant};

const CAPS: &str = "sasl account-tag message-tags server-time echo-message";
const PORT: u16 = 6697;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) struct Session<S> {
    socket: BufReader<S>,
    partial: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Session<S> {
    // Preserve partial lines if select! is interrupted by a delivery.
    async fn read(&mut self) -> Result<IrcMessage> {
        loop {
            let buf = self.socket.fill_buf().await?;
            ensure!(!buf.is_empty(), AssistantImError::Unavailable);
            let end = buf.iter().position(|b| *b == b'\n');
            let size = end.map_or(buf.len(), |i| i + 1);
            ensure!(
                self.partial.len() + size <= 8704,
                AssistantImError::InvalidInput
            );
            self.partial.extend_from_slice(&buf[..size]);
            self.socket.consume(size);
            if end.is_some() {
                let msg = parse_irc_line(std::str::from_utf8(&self.partial)?)
                    .ok_or(AssistantImError::InvalidInput)?;
                self.partial.clear();
                return Ok(msg);
            }
        }
    }

    async fn write(&mut self, line: &str) -> Result<()> {
        ensure!(
            line.len() <= 510 && !line.contains(['\r', '\n', '\0']),
            AssistantImError::InvalidInput
        );
        timeout(
            IO_TIMEOUT,
            self.socket
                .get_mut()
                .write_all(format!("{line}\r\n").as_bytes()),
        )
        .await??;
        Ok(())
    }

    async fn pong(&mut self, m: &IrcMessage) -> Result<()> {
        self.write(&format!(
            "PONG :{}",
            m.params.last().ok_or(AssistantImError::Unavailable)?
        ))
        .await
    }

    pub(super) async fn register(socket: S, nick: &str, password: &str) -> Result<Self> {
        let mut session = Self {
            socket: BufReader::new(socket),
            partial: Vec::new(),
        };
        session.write(&format!("CAP REQ :{CAPS}")).await?;
        session.write(&format!("NICK {nick}")).await?;
        session.write("USER hope 0 * :Hope").await?;
        let mut stage = 0;
        loop {
            let msg = session.read().await?;
            match msg.command.as_str() {
                "PING" => session.pong(&msg).await?,
                "CAP" if stage == 0 => {
                    let caps = msg.params.last().ok_or(AssistantImError::Unavailable)?;
                    ensure!(
                        msg.params.get(1).is_some_and(|action| action == "ACK")
                            && CAPS.split_whitespace().all(|name| caps
                                .split_whitespace()
                                .any(|cap| cap.split('=').next() == Some(name))),
                        AssistantImError::Unavailable
                    );
                    session.write("AUTHENTICATE PLAIN").await?;
                    stage = 1;
                }
                "AUTHENTICATE" if stage == 1 && msg.params == ["+"] => {
                    let auth = STANDARD.encode(format!("\0{nick}\0{password}"));
                    ensure!(auth.len() < 400, AssistantImError::InvalidInput);
                    session.write(&format!("AUTHENTICATE {auth}")).await?;
                    stage = 2;
                }
                "900" if stage == 2 => {
                    ensure!(
                        msg.params
                            .get(2)
                            .is_some_and(|id| id.eq_ignore_ascii_case(nick)),
                        AssistantImError::IdentityInUse
                    );
                    stage = 3;
                }
                "903" if stage == 3 => {
                    session.write("CAP END").await?;
                    stage = 4;
                }
                "001"
                    if stage == 4
                        && msg
                            .params
                            .first()
                            .is_some_and(|id| id.eq_ignore_ascii_case(nick)) =>
                {
                    return Ok(session)
                }
                "NOTICE" | "CAP" => {}
                _ => return Err(AssistantImError::Unavailable.into()),
            }
        }
    }

    pub(super) async fn run(&mut self, nick: &str, inbox: &PrivateInbox) -> Result<()> {
        let mut route = Live::attach(inbox)?;
        let mut pending: Option<Pending> = None;
        let mut due = Instant::now();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(60));
        heartbeat.tick().await;
        let mut ping = None;
        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    ensure!(ping.is_none(), AssistantImError::Unavailable);
                    let token = uuid::Uuid::new_v4().to_string();
                    self.write(&format!("PING :{token}")).await?;
                    ping = Some(token);
                }
                _ = tokio::time::sleep_until(due), if pending.is_some() => return Err(AssistantImError::Unavailable.into()),
                Some(job) = route.jobs.recv(), if pending.is_none() => {
                    job.current(inbox).await?;
                    self.write(&format!("WHOIS {}", job.recipient()?)).await?;
                    pending = Some(Pending {
                        job,
                        verified: false,
                        sent: None,
                    });
                    due = Instant::now() + Duration::from_secs(15);
                }
                frame = self.read() => {
                    let msg = frame?;
                    match msg.command.as_str() {
                        "PING" => self.pong(&msg).await?,
                        "PONG" if msg.params.last() == ping.as_ref() => ping = None,
                        "PRIVMSG" => {
                            if let Some(event) = incoming(&msg, nick) {
                                inbox.consume(event).await?;
                            } else if let Some(id) =
                                pending.as_ref().and_then(|p| p.echo(&msg, nick))
                            {
                                let sent = pending.take().ok_or(AssistantImError::Unavailable)?;
                                let _ = sent.job.result.send(Ok(id));
                            }
                        }
                        "330" | "318" if pending.is_some() => {
                            let p = pending.as_mut().ok_or(AssistantImError::Unavailable)?;
                            let recipient = p.job.recipient()?;
                            ensure!(
                                p.sent.is_none()
                                    && msg
                                        .params
                                        .first()
                                        .is_some_and(|v| v.eq_ignore_ascii_case(nick))
                                    && msg
                                        .params
                                        .get(1)
                                        .is_some_and(|v| v.eq_ignore_ascii_case(recipient)),
                                AssistantImError::Unavailable
                            );
                            if msg.command == "330" {
                                ensure!(
                                    msg.params
                                        .get(2)
                                        .is_some_and(|v| v.eq_ignore_ascii_case(recipient)),
                                    AssistantImError::PermissionDenied
                                );
                                p.verified = true;
                            } else {
                                ensure!(p.verified, AssistantImError::PermissionDenied);
                                p.job.current(inbox).await?;
                                let body = single_line(&p.job.body);
                                self.write(&format!("PRIVMSG {recipient} :{body}")).await?;
                                p.sent = Some(body);
                            }
                        }
                        "NICK" | "ACCOUNT" | "901" | "ERROR" | "401" | "404" | "FAIL" => {
                            return Err(AssistantImError::Unavailable.into())
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

fn single_line(text: &str) -> String {
    let body = text
        .lines()
        .last()
        .filter(|line| {
            line.strip_prefix("Hope ")
                .unwrap_or(line)
                .starts_with(DIRECT_ACTIVATE_COMMAND)
        })
        .unwrap_or(text);
    bounded(&body.trim().replace(char::is_control, " "), 350)
}

struct Pending {
    job: Job,
    verified: bool,
    sent: Option<String>,
}

fn tag<'a>(msg: &'a IrcMessage, name: &str) -> Option<&'a str> {
    msg.tags.get(name)?.as_deref().filter(|s| !s.is_empty())
}

fn author(msg: &IrcMessage) -> Option<&str> {
    let prefix = msg.prefix.as_deref()?;
    if !prefix.contains('!') {
        return None;
    }
    let nick = extract_nick(prefix);
    tag(msg, "account")?
        .eq_ignore_ascii_case(nick)
        .then_some(nick)
}

impl Pending {
    fn echo(&self, msg: &IrcMessage, nick: &str) -> Option<String> {
        if !author(msg)?.eq_ignore_ascii_case(nick)
            || !msg
                .params
                .first()?
                .eq_ignore_ascii_case(self.job.recipient().ok()?)
            || msg.params.get(1)? != self.sent.as_ref()?
        {
            return None;
        }
        Some(tag(msg, "msgid")?.to_owned())
    }
}

pub(super) fn incoming(msg: &IrcMessage, nick: &str) -> Option<DirectInput> {
    let sender = author(msg)?.to_ascii_lowercase();
    let text = msg.params.get(1)?;
    if msg.command != "PRIVMSG"
        || msg.params.len() != 2
        || !msg.params.first()?.eq_ignore_ascii_case(nick)
        || sender.eq_ignore_ascii_case(nick)
        || text.contains('\u{1}')
    {
        return None;
    }
    input(
        ImPlatform::Irc,
        direct(&sender),
        tag(msg, "msgid")?,
        timestamp(tag(msg, "time")?)?,
        text,
        tag(msg, "+draft/reply").or_else(|| tag(msg, "draft/reply")),
    )
}

pub(super) async fn connect(
    server: &str,
    nick: &str,
    password: &str,
) -> Result<Session<tokio_native_tls::TlsStream<TcpStream>>> {
    ensure!(
        irc_identity(server, nick).is_some(),
        AssistantImError::InvalidInput
    );
    timeout(Duration::from_secs(18), async {
        check_url(&format!("https://{server}:{PORT}"), SsrfPolicy::Strict, &[]).await?;
        let addresses = resolve_checked_destination(server, PORT, SsrfPolicy::Strict, &[]).await?;
        let tcp = TcpStream::connect(addresses.as_slice()).await?;
        let connector = tokio_native_tls::TlsConnector::from(native_tls::TlsConnector::new()?);
        let stream = connector.connect(server, tcp).await?;
        Session::register(stream, nick, password).await
    })
    .await?
}

pub(super) async fn receive(
    server: &str,
    nick: &str,
    password: &str,
    inbox: &PrivateInbox,
) -> Result<()> {
    connect(server, nick, password)
        .await?
        .run(nick, inbox)
        .await
}
