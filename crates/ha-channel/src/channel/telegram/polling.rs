use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::api::TelegramBotApi;
use ha_core::channel::types::*;

const MEDIA_CAPTION_KEY: &str = "telegram_media_caption";

pub(crate) fn inbound_caption(msg: &MsgContext) -> Option<&str> {
    if msg.channel_id != ChannelId::Telegram {
        return None;
    }
    msg.raw.get(MEDIA_CAPTION_KEY)?.as_str()
}

/// Run the Telegram long-polling loop.
///
/// Continuously calls `getUpdates` and converts each update into a `MsgContext`,
/// sending it to the inbound channel for processing by the worker.
pub async fn run_polling_loop(
    api: Arc<TelegramBotApi>,
    account_id: String,
    bot_id: i64,
    bot_username: String,
    inbound_tx: mpsc::Sender<InboundEvent>,
    cancel: CancellationToken,
) {
    let mut offset: i32 = 0;
    let poll_timeout: u32 = 30; // seconds
    let mut consecutive_errors: u32 = 0;
    let mut consecutive_timeouts: u32 = 0;
    const MAX_CONSECUTIVE_TIMEOUTS: u32 = 10;
    let max_backoff_secs: u64 = 30;

    app_info!(
        "channel",
        "telegram::polling",
        "Polling loop started for account '{}'",
        account_id
    );

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                app_info!("channel", "telegram::polling", "Polling cancelled for account '{}'", account_id);
                break;
            }
            result = tokio::time::timeout(
                std::time::Duration::from_secs(poll_timeout as u64 + 15),
                // capabilities 声明 ChatType::Channel；getUpdates 默认不返回
                // channel_post，必须在 allowed_updates 显式声明，否则 channel
                // 帖子永远不进 inbound。
                api.get_updates(offset, poll_timeout, &["message", "edited_message", "callback_query", "channel_post"])
            ) => {
                match result {
                    Err(_timeout) => {
                        consecutive_timeouts += 1;
                        if consecutive_timeouts <= 3 || consecutive_timeouts % 10 == 0 {
                            app_warn!("channel", "telegram::polling",
                                "Poll timed out for account '{}' (timeout #{}/{}), reconnecting",
                                account_id, consecutive_timeouts, MAX_CONSECUTIVE_TIMEOUTS);
                        }
                        if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                            app_error!("channel", "telegram::polling",
                                "Account '{}': {} consecutive timeouts — possible network issue. Pausing 60s before retry.",
                                account_id, consecutive_timeouts);
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                            }
                            consecutive_timeouts = 0;
                        }
                        continue;
                    }
                    Ok(result) => match result {
                        Ok(updates) => {
                            consecutive_errors = 0;
                            consecutive_timeouts = 0;

                            for update in updates {
                                offset = update.id.0 as i32 + 1;

                                if let Some(msg_ctx) = convert_update(&api, &update, &account_id, bot_id, &bot_username, &inbound_tx).await {
                                    if let Err(e) = inbound_tx.send(InboundEvent::Message(msg_ctx)).await {
                                        app_error!("channel", "telegram::polling", "Failed to send inbound message: {}", e);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            consecutive_errors += 1;
                            let backoff = std::cmp::min(
                                2u64.pow(consecutive_errors.min(5)),
                                max_backoff_secs,
                            );
                            // Log first 3 errors as warn, then only every 10th to avoid spam
                            if consecutive_errors <= 3 || consecutive_errors % 10 == 0 {
                                app_warn!("channel", "telegram::polling",
                                    "Poll error (attempt {}): {}. Retrying in {}s",
                                    consecutive_errors, e, backoff);
                            } else {
                                app_debug!("channel", "telegram::polling",
                                    "Poll error (attempt {}): {}. Retrying in {}s",
                                    consecutive_errors, e, backoff);
                            }

                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(std::time::Duration::from_secs(backoff)) => {}
                            }
                        }
                    }
                }
            }
        }
    }

    app_info!(
        "channel",
        "telegram::polling",
        "Polling loop stopped for account '{}'",
        account_id
    );
}

/// Convert a teloxide Update into our MsgContext.
/// Returns None if the update doesn't contain a processable message.
///
/// `inbound_tx` is threaded through for the `slash:` callback branch so the
/// shared [`crate::channel::worker::slash_callback::inject_slash_callback`]
/// helper can synthesize `MsgContext` and forward it asynchronously, matching
/// the path taken by Feishu / Discord / Slack / QQ Bot / LINE / Google Chat.
async fn convert_update(
    api: &TelegramBotApi,
    update: &teloxide::types::Update,
    account_id: &str,
    bot_id: i64,
    bot_username: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) -> Option<MsgContext> {
    use teloxide::types::UpdateKind;

    match &update.kind {
        UpdateKind::Message(msg) => convert_message(msg, account_id, bot_id, bot_username).await,
        UpdateKind::EditedMessage(msg) => {
            convert_message(msg, account_id, bot_id, bot_username).await
        }
        // Telegram broadcast channel (ChatType::Channel) post —— polling
        // allowed_updates 中已声明，必须在 convert 端配套，否则更新被静默丢弃
        UpdateKind::ChannelPost(msg) => {
            convert_message(msg, account_id, bot_id, bot_username).await
        }
        UpdateKind::EditedChannelPost(msg) => {
            convert_message(msg, account_id, bot_id, bot_username).await
        }
        UpdateKind::CallbackQuery(cb) => {
            // Handle approval / ask_user / slash callbacks directly (don't create MsgContext)
            if let Some(data) = cb.data.as_ref() {
                if crate::channel::worker::approval::is_approval_callback(data) {
                    handle_approval_callback_query(api, account_id, cb).await;
                    return None;
                }
                if crate::channel::worker::ask_user::is_ask_user_callback(data) {
                    handle_ask_user_callback_query(api, account_id, cb).await;
                    return None;
                }
                if let Some(rest) = data.strip_prefix("slash:") {
                    inject_slash_callback_from_query(cb, account_id, rest, inbound_tx).await;
                    return None;
                }
            }
            None
        }
        _ => None,
    }
}

async fn convert_message(
    msg: &teloxide::types::Message,
    account_id: &str,
    bot_id: i64,
    bot_username: &str,
) -> Option<MsgContext> {
    let caption = msg.caption();
    // A private-assistant pairing secret mistakenly sent to a work bot is
    // discarded before ordinary history, slash commands or model processing.
    let pairing_prefix = ha_core::personal_assistant_im::PAIR_COMMAND.trim_end();
    if [msg.text(), caption]
        .into_iter()
        .flatten()
        .any(|text| text.trim_start().starts_with(pairing_prefix))
    {
        return None;
    }
    // Broadcast channel post 通常没有 msg.from（频道身份发的，无个人 sender），
    // 普通 group/dm 必有 from。from 缺失时用 chat.id 作 sender_id（与频道
    // 等价），sender_name 取 chat.title。bot 自己发的消息仍只能靠 from.id 过滤。
    let from = msg.from.as_ref();

    if let Some(f) = from {
        if f.id.0 as i64 == bot_id {
            return None;
        }
    }

    // Determine chat type
    let chat_type = match msg.chat.kind {
        teloxide::types::ChatKind::Private(_) => ChatType::Dm,
        teloxide::types::ChatKind::Public(ref public) => match public.kind {
            teloxide::types::PublicChatKind::Supergroup(ref sg) => {
                if sg.is_forum {
                    ChatType::Forum
                } else {
                    ChatType::Group
                }
            }
            teloxide::types::PublicChatKind::Group => ChatType::Group,
            teloxide::types::PublicChatKind::Channel(_) => ChatType::Channel,
        },
    };

    // Check if bot was mentioned or replied to (for groups).
    // Instead of filtering here, we pass the flag downstream so the worker
    // can decide based on per-group `requireMention` configuration.
    let was_mentioned = match chat_type {
        ChatType::Dm => true, // DMs are always "addressed"
        ChatType::Group | ChatType::Forum | ChatType::Channel => {
            is_bot_addressed(msg, bot_id, bot_username)
        }
    };

    // Extract text
    let text = msg.text().map(|t| t.to_string());

    let pending_media = super::inbound_media::parse_message_media(msg);
    let had_media = !pending_media.is_empty();

    // Skip if no text and no media
    if text.is_none() && !had_media {
        return None;
    }

    // Thread ID for forum topics
    let thread_id = msg.thread_id.map(|tid| tid.to_string());

    // Reply-to message ID
    let reply_to = msg.reply_to_message().map(|r| r.id.0.to_string());

    // sender_id / sender_name fallback：channel_post 没有 from，用 chat.id +
    // chat.title 等价表达"频道身份"。普通群/私聊有 from 时用 from.id +
    // first_name (+ last_name)
    let (sender_id, sender_name, sender_username) = match from {
        Some(f) => {
            let mut name = f.first_name.clone();
            if let Some(ref last) = f.last_name {
                name.push(' ');
                name.push_str(last);
            }
            (f.id.0.to_string(), Some(name), f.username.clone())
        }
        None => (
            msg.chat.id.0.to_string(),
            msg.chat.title().map(|t| t.to_string()),
            None,
        ),
    };

    let mut raw = serde_json::json!({ "update_id": 0 }); // minimal raw payload
    if had_media {
        if let Some(caption) = caption.filter(|caption| !caption.trim().is_empty()) {
            // A caption accompanies the attachment. Keep it out of `text`,
            // which is also used for control messages such as approvals.
            raw[MEDIA_CAPTION_KEY] = serde_json::Value::String(caption.to_string());
        }
    }
    crate::channel::inbound_media_common::embed_pending_refs(&mut raw, pending_media);

    Some(MsgContext {
        channel_id: ChannelId::Telegram,
        account_id: account_id.to_string(),
        sender_id,
        sender_name,
        sender_username,
        sender_tenant_id: None,
        chat_id: msg.chat.id.0.to_string(),
        chat_type,
        chat_title: msg.chat.title().map(|t| t.to_string()),
        thread_id,
        message_id: msg.id.0.to_string(),
        text,
        media: Vec::new(),
        reply_to_message_id: reply_to,
        timestamp: msg.date,
        was_mentioned,
        raw,
    })
}

/// Handle an approval callback query: submit the approval response, answer the
/// callback query to dismiss the loading spinner, and edit the message to show
/// the result (removing the inline keyboard).
async fn handle_approval_callback_query(
    api: &TelegramBotApi,
    account_id: &str,
    cb: &teloxide::types::CallbackQuery,
) {
    let data = match cb.data.as_ref() {
        Some(d) => d,
        None => return,
    };

    // Handle the approval
    let callback_source = cb
        .message
        .as_ref()
        .and_then(|m| m.regular_message())
        .map(|msg| {
            crate::channel::worker::ask_user::InteractiveCallbackSource::new(
                ha_core::channel::types::ChannelId::Telegram,
                account_id,
                msg.chat.id.0.to_string(),
                msg.thread_id.map(|tid| tid.to_string()).as_deref(),
            )
        });
    let result_text = match crate::channel::worker::approval::handle_approval_callback_with_source(
        data,
        callback_source,
        "telegram::polling",
    )
    .await
    {
        Ok(label) => label.to_string(),
        Err(e) => format!("Error: {}", e),
    };

    // Answer the callback query to dismiss the loading spinner
    if let Err(e) = api
        .answer_callback_query(&cb.id.0, Some(&result_text))
        .await
    {
        app_warn!(
            "channel",
            "telegram::polling",
            "Failed to answer approval callback query: {}",
            e
        );
    }

    // Edit the original message to show the result and remove the inline keyboard
    if let Some(msg) = cb.message.as_ref().and_then(|m| m.regular_message()) {
        let chat_id = msg.chat.id.0;
        let message_id = msg.id.0;

        // Append the result to the original message text
        let original_text = msg.text().unwrap_or("Tool approval");
        let updated_text = format!("{}\n\n{}", original_text, result_text);

        if let Err(e) = api
            .edit_message_text(chat_id, message_id, &updated_text, None)
            .await
        {
            app_warn!(
                "channel",
                "telegram::polling",
                "Failed to edit approval message: {}",
                e
            );
        }

        // Remove inline keyboard
        if let Err(e) = api.remove_inline_keyboard(chat_id, message_id).await {
            app_warn!(
                "channel",
                "telegram::polling",
                "Failed to remove approval keyboard: {}",
                e
            );
        }
    }
}

/// Handle an ask_user callback query: update in-progress answer state (or
/// submit if the last question just got answered), answer the callback query
/// to dismiss the loading spinner, and optionally remove the inline keyboard
/// when the group is fully resolved.
async fn handle_ask_user_callback_query(
    api: &TelegramBotApi,
    account_id: &str,
    cb: &teloxide::types::CallbackQuery,
) {
    let data = match cb.data.as_ref() {
        Some(d) => d,
        None => return,
    };

    let callback_source = cb
        .message
        .as_ref()
        .and_then(|m| m.regular_message())
        .map(|msg| {
            crate::channel::worker::ask_user::InteractiveCallbackSource::new(
                ha_core::channel::types::ChannelId::Telegram,
                account_id,
                msg.chat.id.0.to_string(),
                msg.thread_id.map(|tid| tid.to_string()).as_deref(),
            )
        });
    let result_text = match crate::channel::worker::ask_user::handle_ask_user_callback_with_source(
        data,
        callback_source,
        "telegram::polling",
    )
    .await
    {
        Ok(label) => label.to_string(),
        Err(e) => format!("Error: {}", e),
    };

    if let Err(e) = api
        .answer_callback_query(&cb.id.0, Some(&result_text))
        .await
    {
        app_warn!(
            "channel",
            "telegram::polling",
            "Failed to answer ask_user callback query: {}",
            e
        );
    }

    // Only remove keyboard when the whole group is done (Answered / Cancelled).
    let finished = result_text.contains("Answered") || result_text.contains("Cancelled");
    if finished {
        if let Some(msg) = cb.message.as_ref().and_then(|m| m.regular_message()) {
            let chat_id = msg.chat.id.0;
            let message_id = msg.id.0;
            let original_text = msg.text().unwrap_or("Question");
            let updated_text = format!("{}\n\n{}", original_text, result_text);
            let _ = api
                .edit_message_text(chat_id, message_id, &updated_text, None)
                .await;
            let _ = api.remove_inline_keyboard(chat_id, message_id).await;
        }
    }
}

/// Re-inject a `slash:<cmd> <arg>` Telegram CallbackQuery as a synthetic
/// inbound `/cmd arg` via the shared helper, so all 7 button-capable channels
/// share one synthesis path. Telegram is one of the few channels that can
/// derive `chat_type` directly from the teloxide `Message` envelope (no
/// channel_db lookup needed) — but the helper signature accepts that loss
/// gracefully (DB lookup falls back to whatever `Message` would have given
/// us, then `Dm`).
async fn inject_slash_callback_from_query(
    cb: &teloxide::types::CallbackQuery,
    account_id: &str,
    rest: &str,
    inbound_tx: &mpsc::Sender<InboundEvent>,
) {
    let Some(msg) = cb.message.as_ref().and_then(|m| m.regular_message()) else {
        app_warn!(
            "channel",
            "telegram::polling",
            "[{}] slash callback dropped: callback has no regular message ({})",
            account_id,
            rest
        );
        return;
    };

    let chat_id = msg.chat.id.0.to_string();
    let thread_id = msg.thread_id.map(|tid| tid.to_string());
    let sender_id = cb.from.id.0.to_string();
    let message_id = msg.id.0.to_string();

    crate::channel::worker::slash_callback::inject_slash_callback(
        ChannelId::Telegram,
        account_id,
        &chat_id,
        thread_id.as_deref(),
        &sender_id,
        &message_id,
        rest,
        inbound_tx,
        "telegram::polling",
    )
    .await;
}

/// Check if the bot is addressed in a group message.
///
/// Returns true if:
/// - The message is a reply to the bot's message
/// - The message text contains @bot_username
/// - The message text starts with a / command
fn is_bot_addressed(msg: &teloxide::types::Message, bot_id: i64, bot_username: &str) -> bool {
    // Reply to bot's message
    if let Some(reply) = msg.reply_to_message() {
        if let Some(from) = reply.from.as_ref() {
            if from.id.0 as i64 == bot_id {
                return true;
            }
        }
    }

    // @mention in text
    if let Some(text) = msg.text() {
        let mention = format!("@{}", bot_username);
        if text.contains(&mention) {
            return true;
        }
        // Also check entities for bot_command type
        if text.starts_with('/') {
            return true;
        }
    }

    // Check for mention entities
    if let Some(entities) = msg.entities() {
        for entity in entities {
            if let teloxide::types::MessageEntityKind::Mention = entity.kind {
                if let Some(text) = msg.text() {
                    // Safe UTF-8 extraction: use char boundaries instead of byte offsets
                    let mention_text: String = text
                        .chars()
                        .skip(entity.offset)
                        .take(entity.length)
                        .collect();
                    if mention_text.eq_ignore_ascii_case(&format!("@{}", bot_username)) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo_message(caption: &str) -> teloxide::types::Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 10, "date": 1700000000,
            "chat":{"id":42, "type":"private", "first_name":"Owner"},
            "from":{"id":42, "is_bot":false, "first_name":"Owner"},
            "photo":[{"file_id":"photo-id", "file_unique_id":"unique-id", "width":32, "height":32}],
            "caption":caption
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn inbound_media_caption_is_retained_separately_from_control_text() {
        let message = photo_message("用图里的内容写一段说明");
        let inbound = convert_message(&message, "telegram-account", 100, "hope_bot")
            .await
            .unwrap();
        assert_eq!(inbound_caption(&inbound), Some("用图里的内容写一段说明"));
        assert!(inbound.text.is_none());
        assert!(crate::channel::inbound_media_common::has_pending_refs(
            &inbound
        ));
    }

    #[tokio::test]
    async fn work_bot_ignores_a_caption_with_a_private_assistant_pairing_command() {
        let pairing_prefix = ha_core::personal_assistant_im::PAIR_COMMAND;
        let message = photo_message(&format!("  {pairing_prefix}test-only"));
        assert!(
            convert_message(&message, "telegram-account", 100, "hope_bot")
                .await
                .is_none()
        );
    }
}
