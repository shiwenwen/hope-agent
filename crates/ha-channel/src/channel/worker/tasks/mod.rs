//! Direct, human-operated task controls. Never route these commands through a
//! model, persist their confirmation codes, or grant rights to all recipients.
mod schedule;
mod view;
mod words;

use super::dispatcher::allows_inbound;
use super::menu::{label, refresh, Menu};
use super::slash::ChannelSlashOutcome;
use chrono::{DateTime, Utc};
use ha_core::blocking::run_blocking;
use ha_core::channel::db::{ChannelConversation, ChannelDB};
use ha_core::channel::traits::ChannelPlugin;
use ha_core::channel::types::{
    ChannelAccountConfig, ChannelId, ChatType, MsgContext, SETTINGS_KEY_TASK_MANAGER_IDS,
};
use ha_core::cron::{
    compute_next_run, CronDB, CronDeliveryTarget, CronJob, CronJobStatus, CronPayload, ScheduleEdit,
};
use ha_core::session::SessionDB;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

pub(crate) fn heading() -> &'static str {
    words::tasks()
}

fn manager(account: &ChannelAccountConfig, sender: &str) -> bool {
    !sender.trim().is_empty()
        && sender.trim() != "*"
        && account
            .settings
            .get(SETTINGS_KEY_TASK_MANAGER_IDS)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(sender)))
}

fn private(msg: &MsgContext) -> bool {
    msg.chat_type == ChatType::Dm
        && matches!(
            msg.channel_id,
            ChannelId::WeChat | ChannelId::Feishu | ChannelId::Telegram
        )
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    channel: String,
    account: String,
    chat: String,
    thread: Option<String>,
    sender: String,
    session: String,
    attach: i64,
    generation: i64,
}

impl Scope {
    fn from_chat(msg: &MsgContext, session: &str, chat: &ChannelConversation) -> Option<Self> {
        if !private(msg)
            || chat.chat_type != "dm"
            || chat.session_id != session
            || chat.channel_id != msg.channel_id.to_string()
            || chat.account_id != msg.account_id
            || chat.chat_id != msg.chat_id
            || chat.thread_id != msg.thread_id
            || chat.sender_id.as_deref() != Some(&msg.sender_id)
            || msg.sender_id.trim().is_empty()
        {
            return None;
        }
        Some(Self {
            channel: chat.channel_id.clone(),
            account: chat.account_id.clone(),
            chat: chat.chat_id.clone(),
            thread: chat.thread_id.clone(),
            sender: msg.sender_id.clone(),
            session: session.into(),
            attach: chat.id,
            generation: chat.binding_generation,
        })
    }

    fn target<'a>(&self, job: &'a CronJob) -> Option<&'a CronDeliveryTarget> {
        job.delivery_targets.iter().find(|t| {
            !t.stale
                && self.channel == t.channel_id
                && self.account == t.account_id
                && self.chat == t.chat_id
                && self.thread == t.thread_id
        })
    }

    fn visible(&self, job: &CronJob) -> bool {
        match &job.payload {
            CronPayload::SessionLoop { .. } => false,
            CronPayload::SessionTurn { session_id, .. } => *session_id == self.session,
            CronPayload::AgentTurn { .. } => self.target(job).is_some(),
        }
    }

    /// Navigation identifiers are short references, never permissions.
    /// A stale row may disappear but cannot select another list position.
    fn key(&self, job: &CronJob) -> String {
        let raw = format!(
            "{}:{}:{}:{}:{}:{}",
            self.session,
            self.attach,
            self.generation,
            job.id,
            job.revision,
            job.status.as_str()
        );
        blake3::hash(raw.as_bytes()).to_hex()[..10].to_string()
    }
}

#[derive(Clone)]
struct Store {
    channels: Arc<ChannelDB>,
    sessions: Arc<SessionDB>,
    cron: Arc<CronDB>,
}

impl Store {
    fn current() -> anyhow::Result<Self> {
        Ok(Self {
            channels: ha_core::get_channel_db()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Channel DB unavailable"))?,
            sessions: ha_core::require_session_db()?.clone(),
            cron: ha_core::get_cron_db()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Cron DB unavailable"))?,
        })
    }

    fn scope(
        &self,
        plugin: &dyn ChannelPlugin,
        msg: &MsgContext,
        session: &str,
    ) -> anyhow::Result<Scope> {
        let config = ha_core::config::cached_config();
        let account = config
            .channels
            .find_account(&msg.account_id)
            .filter(|a| allows_inbound(plugin, a, msg) && manager(a, &msg.sender_id));
        anyhow::ensure!(
            account.is_some()
                && self
                    .sessions
                    .get_session(session)?
                    .is_some_and(|s| !s.incognito),
            "Task access unavailable"
        );
        self.channels
            .get_conversation_by_session(session)?
            .and_then(|chat| Scope::from_chat(msg, session, &chat))
            .ok_or_else(|| anyhow::anyhow!("Task route expired"))
    }
}

struct Pending {
    scope: Scope,
    id: String,
    key: String,
    next: Option<String>,
    running: Option<String>,
    edit: ScheduleEdit,
    expires: Instant,
    /// Avoid confirming a preview after the displayed next run has passed.
    preview_next: Option<DateTime<Utc>>,
}

static PENDING: LazyLock<Mutex<lru::LruCache<String, Pending>>> =
    LazyLock::new(|| Mutex::new(lru::LruCache::new(512.try_into().unwrap())));

fn remember(pending: Pending) -> Option<String> {
    let mut entries = PENDING.lock().ok()?;
    let token = uuid::Uuid::new_v4().simple().to_string()[..16].to_string();
    entries.put(token.clone(), pending);
    Some(token)
}

fn consume(scope: &Scope, token: &str) -> Option<Pending> {
    let mut entries = PENDING.lock().ok()?;
    if entries.peek(token)?.scope != *scope {
        return None;
    }
    let entry = entries.pop(token)?;
    (entry.expires > Instant::now()).then_some(entry)
}

fn stale() -> Menu {
    Menu::new(format!("{} /tasks", refresh()), false)
}

fn preview(scope: &Scope, job: &CronJob, edit: ScheduleEdit, buttons: bool) -> Menu {
    use ScheduleEdit::*;
    let active = job.status == CronJobStatus::Active;
    let (description, upcoming) = match &edit {
        Pause if active => (format!("{} → {}", words::active(), words::paused()), None),
        Resume if job.status == CronJobStatus::Paused => (
            format!("{} → {}", words::paused(), words::active()),
            Some(&job.schedule),
        ),
        Reschedule(next)
            if job.running_at.is_none() && (active || job.status == CronJobStatus::Paused) =>
        {
            (
                format!(
                    "{} · {}\n{} → {}",
                    words::retime(),
                    view::status(job),
                    schedule::display(&job.schedule),
                    schedule::display(next)
                ),
                active.then_some(next),
            )
        }
        _ => return stale(),
    };
    let mut body = format!("{}\n{description}", view::name(job));
    let mut preview_next = None;
    if let Some(schedule) = upcoming {
        let Some(next) = compute_next_run(schedule, &Utc::now()) else {
            return view::time_menu(scope, job, buttons, true);
        };
        body.push_str(&format!(
            "\n{} · {}",
            words::next_run(),
            schedule::when(schedule, next)
        ));
        preview_next = Some(next);
    }
    if job.running_at.is_some() {
        body.push_str(&format!("\n{}", words::ongoing()));
    }
    body.push_str(&format!("\n{}", words::expires()));
    let Some(token) = remember(Pending {
        scope: scope.clone(),
        id: job.id.clone(),
        key: scope.key(job),
        next: job.next_run_at.clone(),
        running: job.running_at.clone(),
        edit,
        expires: Instant::now() + Duration::from_secs(300),
        preview_next,
    }) else {
        return stale();
    };
    let mut menu = Menu::new(body, buttons);
    menu.row([
        (
            format!("✓ {}", words::confirm()),
            format!("tasks confirm {token}"),
        ),
        (words::cancel().into(), format!("tasks cancel {token}")),
    ]);
    menu
}

enum Step {
    Display(Menu),
    Commit(Box<Pending>, Box<CronJob>),
}

fn open(store: &Store, scope: &Scope, args: &str, buttons: bool) -> anyhow::Result<Step> {
    let parts = args.split_whitespace().collect::<Vec<_>>();
    let parts = parts.as_slice();
    if let [verb @ ("confirm" | "cancel"), token] = parts {
        let Some(pending) = consume(scope, token) else {
            return Ok(Step::Display(stale()));
        };
        let Some(job) = store.cron.get_job(&pending.id)?.filter(|j| {
            scope.visible(j)
                && scope.key(j) == pending.key
                && j.next_run_at == pending.next
                && j.running_at == pending.running
        }) else {
            return Ok(Step::Display(stale()));
        };
        if *verb == "cancel" {
            return Ok(Step::Display(view::detail(scope, &job, buttons)));
        }
        return Ok(Step::Commit(Box::new(pending), Box::new(job)));
    }

    let jobs: Vec<_> = store
        .cron
        .list_jobs()?
        .into_iter()
        .filter(|j| scope.visible(j))
        .collect();
    let page = match parts {
        [] => Some(1),
        ["page", n] => Some(n.parse::<usize>().unwrap_or_default()),
        _ => None,
    };
    if let Some(page) = page {
        return Ok(Step::Display(view::list(scope, &jobs, page, buttons)));
    }
    let key = match parts {
        [key] | [_, key, ..] => *key,
        [] => "",
    };
    let mut matches = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| scope.key(job) == key);
    let Some((index, job)) = matches.next().filter(|_| matches.next().is_none()) else {
        return Ok(Step::Display(stale()));
    };
    let menu = match parts {
        [_] => view::detail(scope, job, buttons),
        // Return to this task even if another job has been added since opening it.
        ["list", _] => view::list(scope, &jobs, index / view::PAGE_SIZE + 1, buttons),
        ["history", _] => view::history(store, scope, job, 1, buttons)?,
        ["history", _, page] => {
            view::history(store, scope, job, page.parse().unwrap_or_default(), buttons)?
        }
        ["pause", _] => preview(scope, job, ScheduleEdit::Pause, buttons),
        ["resume", _] => preview(scope, job, ScheduleEdit::Resume, buttons),
        ["time", _] => view::time_menu(scope, job, buttons, false),
        ["time", _, args @ ..] => {
            match schedule::change(&job.schedule, &args.join(" "), Utc::now()) {
                Some(next) => preview(scope, job, ScheduleEdit::Reschedule(next), buttons),
                None => view::time_menu(scope, job, buttons, true),
            }
        }
        _ => stale(),
    };
    Ok(Step::Display(menu))
}

/// Confirming a preview is a fresh authorization decision. Re-read the account,
/// exact attach, session privacy and job after the async preflight. The SQLite
/// write compares live scheduling fields as well as the owner revision.
async fn execute(
    msg: &MsgContext,
    plugin: &Arc<dyn ChannelPlugin>,
    session: &str,
    args: &str,
    buttons: bool,
) -> anyhow::Result<Menu> {
    let store = Store::current()?;
    let context = (
        store.clone(),
        plugin.clone(),
        msg.clone(),
        session.to_owned(),
        args.to_owned(),
    );
    let (scope, step) = run_blocking(move || -> anyhow::Result<_> {
        let (db, plugin, msg, session, args) = context;
        let scope = db.scope(plugin.as_ref(), &msg, &session)?;
        let step = open(&db, &scope, &args, buttons)?;
        anyhow::ensure!(
            db.scope(plugin.as_ref(), &msg, &session)? == scope,
            "Task route changed"
        );
        Ok((scope, step))
    })
    .await?;
    let (pending, current) = match step {
        Step::Display(view) => return Ok(view),
        Step::Commit(pending, current) => (pending, current),
    };

    // A human can always stop future occurrences of an authorized task,
    // even when preflight would currently prevent it from running.
    if !matches!(pending.edit, ScheduleEdit::Pause) {
        let mut candidate = (*current).clone();
        if let ScheduleEdit::Reschedule(ref schedule) = pending.edit {
            candidate.schedule = schedule.clone();
        }
        if !ha_core::cron_hooks::preflight_remote_update(
            store.cron.clone(),
            store.sessions.clone(),
            candidate,
        )
        .await?
        {
            return Ok(Menu::new(
                format!("{} {}", words::not_saved(), words::desktop()),
                false,
            ));
        }
    }
    let msg = msg.clone();
    let plugin = plugin.clone();
    run_blocking(move || {
        if pending.expires <= Instant::now()
            || pending.preview_next.is_some_and(|t| t <= Utc::now())
            || store.scope(plugin.as_ref(), &msg, &scope.session)? != scope
            || !store.cron.edit_schedule_cas(&current, &pending.edit)?
        {
            return Ok(stale());
        }
        if let Some(bus) = ha_core::get_event_bus() {
            bus.emit("cron:jobs_changed", serde_json::json!({"jobId":current.id}));
        }
        let mut result = Menu::new(format!("✓ {}", words::saved()), buttons);
        if let Ok(Some(latest)) = store.cron.get_job(&current.id) {
            if latest.revision == current.revision + 1 && scope.visible(&latest) {
                result = view::detail(&scope, &latest, buttons);
                result.content = format!("✓ {}\n{}", words::saved(), result.content);
            }
        }
        Ok(result)
    })
    .await
}

pub(super) async fn handle(
    msg: &MsgContext,
    plugin: &Arc<dyn ChannelPlugin>,
    account: &ChannelAccountConfig,
    session: &str,
    args: &str,
    buttons: bool,
) -> ChannelSlashOutcome {
    if !private(msg) {
        return Menu::new(words::private_only(), false).reply();
    }
    if !manager(account, &msg.sender_id) {
        return Menu::new(
            format!("{}\n{}", words::authorize(), label(&msg.sender_id, 160)),
            false,
        )
        .reply();
    }
    match execute(msg, plugin, session, args, buttons).await {
        Ok(view) => view.reply(),
        Err(_) => {
            app_warn!(
                "channel",
                "worker",
                "Task controls unavailable or permission changed"
            );
            Menu::new(format!("{} /tasks", words::desktop()), false).reply()
        }
    }
}

#[cfg(test)]
mod tests;
