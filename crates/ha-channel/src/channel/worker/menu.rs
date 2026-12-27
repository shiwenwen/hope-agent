//! Shared, transport-independent controls for IM-only menus.
use super::ask_user::InteractiveAttachIdentity;
use super::slash::ChannelSlashOutcome;
use ha_core::channel::db::ChannelDB;
use ha_core::channel::types::InlineButton;
use ha_core::i18n::{current_ui_locale, pick_locale};

pub(super) fn tr(row: [&'static str; 12]) -> &'static str {
    pick_locale(current_ui_locale(), row)
}

pub(super) fn refresh() -> &'static str {
    tr([
        "内容已变化或操作已失效，请重新打开。",
        "內容已變更或操作已失效，請重新開啟。",
        "This view has changed or expired. Open it again.",
        "内容が変更されたか期限切れです。開き直してください。",
        "내용이 변경되었거나 만료되었습니다. 다시 열어 주세요.",
        "El contenido ha cambiado o caducado. Vuelve a abrirlo.",
        "O conteúdo mudou ou expirou. Abra novamente.",
        "Данные изменились или устарели. Откройте заново.",
        "تغيّر المحتوى أو انتهت صلاحيته. افتحه من جديد.",
        "İçerik değişti veya süresi doldu. Yeniden açın.",
        "Nội dung đã thay đổi hoặc hết hạn. Hãy mở lại.",
        "Kandungan berubah atau tamat tempoh. Buka semula.",
    ])
}

pub(super) fn label(value: &str, max_chars: usize) -> String {
    let cleaned = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = cleaned.chars().filter(|c| {
        !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    let mut out = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

#[derive(Default)]
pub(super) struct Menu {
    pub content: String,
    pub buttons: Vec<Vec<InlineButton>>,
    interactive: bool,
}

impl Menu {
    pub fn new(content: impl Into<String>, interactive: bool) -> Self {
        Self {
            content: content.into(),
            interactive,
            ..Default::default()
        }
    }

    /// One visible command for each action, even on text-only transports.
    pub fn row(&mut self, actions: impl IntoIterator<Item = (String, String)>) {
        let mut row = Vec::new();
        for (title, command) in actions {
            if self.interactive {
                row.push(InlineButton {
                    text: title,
                    callback_data: Some(format!("slash:{command}")),
                    url: None,
                });
            } else {
                self.content.push_str(&format!("\n{title}  /{command}"));
            }
        }
        if !row.is_empty() {
            self.buttons.push(row);
        }
    }

    pub fn page_links(&mut self, command: &str, page: usize, pages: usize) {
        let mut links = Vec::new();
        if page > 2 {
            links.push(("⇤ 1".into(), format!("{command} 1")));
        }
        if page > 1 {
            links.push((format!("‹ {}", page - 1), format!("{command} {}", page - 1)));
        }
        if page < pages {
            links.push((format!("{} ›", page + 1), format!("{command} {}", page + 1)));
        }
        if page + 1 < pages {
            links.push((format!("{pages} ⇥"), format!("{command} {pages}")));
        }
        self.row(links);
    }

    pub fn reply(self) -> ChannelSlashOutcome {
        ChannelSlashOutcome::Reply {
            content: self.content,
            new_session_id: None,
            buttons: self.buttons,
        }
    }
}

use ha_core::channel::types::{ChannelId, MsgContext, ReplyStreamError, ReplyStreamErrorKind};
use std::sync::{LazyLock, Mutex};

pub(super) fn is_control(text: Option<&str>) -> bool {
    text.and_then(|text| ha_core::slash_defs::parser::parse(text).ok())
        .is_some_and(|(name, _)| matches!(name.as_str(), "tasks" | "model" | "models"))
}

pub(super) fn private_view(text: &str) -> bool {
    ha_core::slash_defs::parser::parse(text).is_ok_and(|(name, args)| {
        name == "tasks"
            || name == "models"
            || (name == "model" && (args.is_empty() || super::model_picker::is_navigation(&args)))
    })
}

/// A provider callback alone (in particular Telegram callback_data) is not
/// authority to replace an arbitrary message. Only edit a menu this process
/// delivered to the same user on this exact route, once per displayed view.
#[derive(Hash, Eq, PartialEq)]
struct Origin {
    binding: InteractiveAttachIdentity,
    sender: String,
    message: String,
}

impl Origin {
    fn new(msg: &MsgContext, binding: &InteractiveAttachIdentity, message: &str) -> Self {
        Self {
            binding: binding.clone(),
            sender: msg.sender_id.clone(),
            message: message.into(),
        }
    }
}

/// Capture the binding *before* dispatch. Never grant a menu to a replacement
/// session if a switch takes place while the provider is sending the message.
pub(super) async fn capture(
    db: &ChannelDB,
    msg: &MsgContext,
    session: &str,
) -> Option<InteractiveAttachIdentity> {
    if !editable(msg) || msg.sender_id.trim().is_empty() {
        return None;
    }
    let db = db.clone();
    let sid = session.to_owned();
    let chat = ha_core::blocking::run_blocking(move || db.get_conversation_by_session(&sid))
        .await
        .ok()??;
    if chat.channel_id != msg.channel_id.to_string()
        || chat.account_id != msg.account_id
        || chat.chat_id != msg.chat_id
        || chat.thread_id != msg.thread_id
    {
        return None;
    }
    InteractiveAttachIdentity::from_conversation(session, &chat).ok()
}

static VIEWS: LazyLock<Mutex<lru::LruCache<Origin, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(lru::LruCache::new(512.try_into().unwrap())));

fn editable(msg: &MsgContext) -> bool {
    matches!(msg.channel_id, ChannelId::Feishu | ChannelId::Telegram)
}

pub(super) fn remember(
    msg: &MsgContext,
    binding: Option<&InteractiveAttachIdentity>,
    message: Option<&str>,
    buttons: &[Vec<InlineButton>],
) {
    let (Some(binding), Some(id)) = (binding, message.filter(|s| !s.is_empty())) else {
        return;
    };
    if !editable(msg) || buttons.is_empty() {
        return;
    }
    let commands = buttons
        .iter()
        .flatten()
        .filter_map(|b| {
            b.callback_data
                .as_ref()?
                .strip_prefix("slash:")
                .map(str::to_owned)
        })
        .collect();
    if let Ok(mut views) = VIEWS.lock() {
        views.put(Origin::new(msg, binding, id), commands);
    }
}

pub(super) enum Action {
    Send,
    Edit,
    Expired,
}

pub(super) fn action(msg: &MsgContext, binding: Option<&InteractiveAttachIdentity>) -> Action {
    let Some(rest) = msg.raw.get("slash_callback_rest").and_then(|v| v.as_str()) else {
        return Action::Send;
    };
    if !editable(msg) {
        return Action::Send;
    }
    if msg.text.as_deref().and_then(|t| t.strip_prefix('/')) != Some(rest) {
        return Action::Expired;
    }
    let Some(binding) = binding else {
        return Action::Expired;
    };
    let key = Origin::new(msg, binding, &msg.message_id);
    if let Ok(mut views) = VIEWS.lock() {
        if views
            .peek(&key)
            .is_some_and(|commands| commands.iter().any(|cmd| cmd == rest))
        {
            views.pop(&key);
            return Action::Edit;
        }
    }
    Action::Expired
}

pub(super) fn safe_fallback(error: &ReplyStreamError) -> bool {
    !matches!(
        error.kind,
        ReplyStreamErrorKind::Ambiguous | ReplyStreamErrorKind::RateLimited
    )
}
