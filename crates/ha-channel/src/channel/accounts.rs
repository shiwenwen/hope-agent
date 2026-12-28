//! Channel account CRUD helpers shared by the Tauri command layer and the
//! HTTP server. Both used to inline nearly-identical versions of this logic;
//! keeping it here means lifecycle management (auto-start, restart-on-change,
//! WeChat persisted-state cleanup) stays in exactly one place.

use anyhow::{anyhow, Result};
use serde_json::Value;
use uuid::Uuid;

use ha_core::channel::types::{ChannelAccountConfig, ChannelId, SecurityConfig};

/// Extract a stable identity string from a channel account's credential blob
/// so we can detect "same bot added twice". Returns `None` when credentials
/// don't carry a meaningful identifier yet (e.g. WeChat before QR login,
/// iMessage which has no credentials at all) — in that case duplicate
/// detection is skipped rather than false-positive on empty strings.
fn credential_fingerprint(channel_id: &ChannelId, credentials: &Value) -> Option<String> {
    let str_field = |key: &str| -> Option<String> {
        credentials
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    match channel_id {
        ChannelId::Telegram | ChannelId::Discord | ChannelId::WhatsApp => str_field("token"),
        ChannelId::Slack => str_field("botToken"),
        ChannelId::Feishu | ChannelId::QqBot => str_field("appId"),
        ChannelId::Line => str_field("channelAccessToken"),
        ChannelId::WeCom => str_field("botId"),
        ChannelId::WeChat => str_field("userId")
            .or_else(|| str_field("remoteAccountId"))
            .or_else(|| str_field("token")),
        ChannelId::Signal => str_field("account"),
        ChannelId::Irc => {
            let server = str_field("server")?;
            let port = credentials
                .get("port")
                .and_then(|v| v.as_u64())
                .unwrap_or(6697);
            let nick = str_field("nick")?;
            Some(format!("{}:{}|{}", server, port, nick))
        }
        ChannelId::GoogleChat => {
            let raw = str_field("credentialsJson")?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                if let Some(email) = parsed.get("client_email").and_then(|v| v.as_str()) {
                    let trimmed = email.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
            Some(raw)
        }
        ChannelId::IMessage => None,
        ChannelId::Custom(_) => str_field("token"),
    }
}

/// Find an existing account whose credentials resolve to the same
/// fingerprint, optionally excluding the account being updated. Only accounts
/// on the same `channel_id` are compared — sharing a token string across
/// different platforms would be a coincidence, not a duplicate bot.
fn find_duplicate_account<'a>(
    accounts: &'a [ChannelAccountConfig],
    channel_id: &ChannelId,
    fingerprint: &str,
    exclude_id: Option<&str>,
) -> Option<&'a ChannelAccountConfig> {
    accounts.iter().find(|a| {
        if exclude_id.is_some_and(|eid| eid == a.id) {
            return false;
        }
        if &a.channel_id != channel_id {
            return false;
        }
        credential_fingerprint(&a.channel_id, &a.credentials).as_deref() == Some(fingerprint)
    })
}

/// Error prefix used by `add_account` / `update_account` when duplicate
/// credentials are detected. The frontend matches on this prefix to show a
/// localized "this bot is already added" hint. Kept as a prefix (not a bare
/// code) so CLI / HTTP consumers still get a readable message.
pub const DUPLICATE_CREDENTIAL_ERROR_PREFIX: &str = "DUPLICATE_CREDENTIAL";

/// Patch for [`update_account`]. `None` fields are left untouched; an empty
/// `agent_id` string clears the account's override back to the default.
#[derive(Debug, Default)]
pub struct UpdateAccountParams {
    pub label: Option<String>,
    pub enabled: Option<bool>,
    pub agent_id: Option<String>,
    pub auto_approve_tools: Option<bool>,
    pub notify_session_eviction: Option<bool>,
    pub notify_startup: Option<bool>,
    pub credentials: Option<Value>,
    pub settings: Option<Value>,
    pub security: Option<SecurityConfig>,
}

/// Whether a completed config mutation can make a previously parked delivery
/// resolve as GUI-only `Absent`. Enabling does not notify here: the surface is
/// still `Unavailable` until `ChannelRegistry::start_account` succeeds and
/// emits the same event. `None` means the persisted account was removed.
fn persisted_change_makes_delivery_surface_absent(
    previous_enabled: Option<bool>,
    persisted_enabled: Option<bool>,
) -> bool {
    matches!(
        (previous_enabled, persisted_enabled),
        (Some(true), Some(false)) | (Some(_), None)
    )
}

/// Create a new channel account, persist it, and auto-start if enabled.
/// Returns the generated account id.
pub async fn add_account(
    channel_id: String,
    label: String,
    agent_id: Option<String>,
    credentials: Value,
    settings: Value,
    security: SecurityConfig,
) -> Result<String> {
    let id = format!(
        "{}-{}",
        channel_id,
        Uuid::new_v4()
            .to_string()
            .split('-')
            .next()
            .unwrap_or("0000")
    );
    let parsed_channel_id: ChannelId = serde_json::from_value(Value::String(channel_id.clone()))
        .map_err(|e| anyhow!("Invalid channel_id '{}': {}", channel_id, e))?;

    let account = ChannelAccountConfig {
        id: id.clone(),
        channel_id: parsed_channel_id.clone(),
        label,
        enabled: true,
        agent_id,
        credentials,
        settings,
        security,
        auto_approve_tools: false,
        notify_session_eviction: parsed_channel_id != ChannelId::WeCom,
        notify_startup: parsed_channel_id != ChannelId::WeCom,
    };
    let _direct_guard =
        crate::personal_assistant_im::direct_bot_guard(&parsed_channel_id, &account.credentials)
            .await?;
    let _telegram_guard = if parsed_channel_id == ChannelId::Telegram {
        Some(crate::personal_assistant_im::configuration_guard().await?)
    } else {
        None
    };
    let telegram_bot = if parsed_channel_id == ChannelId::Telegram {
        Some(
            crate::personal_assistant_im::reserve_ordinary_bot(
                &id,
                &account.credentials,
                &account.settings,
            )
            .await?,
        )
    } else {
        None
    };

    // Duplicate check + push happen inside `mutate_config_async` so two
    // concurrent add_account calls can't both pass the check on the same
    // credential and then race-write the config file — clone-then-save
    // clobbers the loser silently (config write red line #7).
    let account_for_write = account.clone();
    let saved =
        ha_core::config::mutate_config_async(("channels.add", "channel.accounts"), move |store| {
            if let Some(fp) = credential_fingerprint(
                &account_for_write.channel_id,
                &account_for_write.credentials,
            ) {
                if let Some(existing) = find_duplicate_account(
                    &store.channels.accounts,
                    &account_for_write.channel_id,
                    &fp,
                    None,
                ) {
                    anyhow::bail!("{}: {}", DUPLICATE_CREDENTIAL_ERROR_PREFIX, existing.label);
                }
            }
            store.channels.accounts.push(account_for_write);
            Ok(())
        })
        .await;
    if let Some(bot_id) = telegram_bot {
        crate::personal_assistant_im::finish_ordinary_bot_reservation(&id, bot_id, saved.is_ok())
            .await?;
    }
    saved?;

    if account.enabled {
        if let Some(registry) = ha_core::get_channel_registry() {
            if let Err(e) = registry.start_account(&account).await {
                super::start_watchdog::register_failure(&account, &e).await;
            }
        }
    }

    Ok(id)
}

/// Apply `params` to the named account and manage registry lifecycle
/// transitions (start/stop/restart) based on the before/after enabled state.
pub async fn update_account(account_id: &str, params: UpdateAccountParams) -> Result<()> {
    let snapshot = ha_core::config::cached_config()
        .channels
        .find_account(account_id)
        .cloned()
        .ok_or_else(|| anyhow!("Account not found"))?;
    let _direct_guard = if params.credentials.is_some() || params.enabled == Some(true) {
        crate::personal_assistant_im::direct_bot_guard(
            &snapshot.channel_id,
            params.credentials.as_ref().unwrap_or(&snapshot.credentials),
        )
        .await?
    } else {
        None
    };
    let check_identity = snapshot.channel_id == ChannelId::Telegram
        && (params.credentials.is_some()
            || params.settings.is_some()
            || params.enabled == Some(true));
    let _telegram_guard = if snapshot.channel_id == ChannelId::Telegram {
        Some(crate::personal_assistant_im::configuration_guard().await?)
    } else {
        None
    };
    let telegram_bot = if check_identity {
        Some(
            crate::personal_assistant_im::reserve_ordinary_bot(
                account_id,
                params.credentials.as_ref().unwrap_or(&snapshot.credentials),
                params.settings.as_ref().unwrap_or(&snapshot.settings),
            )
            .await?,
        )
    } else {
        None
    };
    let check_direct_identity = _direct_guard.is_some();
    let expected_credentials = snapshot.credentials;
    // All dup-check + patch application run inside `mutate_config_async` so a
    // concurrent write can't win the save race and clobber this update (config
    // write red line #7). Registry lifecycle (start/stop/restart) is async and
    // must stay outside — the closure signature is sync.
    let account_id_owned = account_id.to_string();
    let saved = ha_core::config::mutate_config_async(
        ("channels.update", "channel.accounts"),
        move |store| {
            let idx = store
                .channels
                .accounts
                .iter()
                .position(|a| a.id == account_id_owned)
                .ok_or_else(|| anyhow!("Account '{}' not found", account_id_owned))?;
            let channel_id = store.channels.accounts[idx].channel_id.clone();
            if (check_identity || check_direct_identity)
                && store.channels.accounts[idx].credentials != expected_credentials
            {
                return Err(
                    ha_core::personal_assistant_im::AssistantImError::StaleGeneration.into(),
                );
            }

            if let Some(new_credentials) = params.credentials.as_ref() {
                if let Some(fp) = credential_fingerprint(&channel_id, new_credentials) {
                    if let Some(existing) = find_duplicate_account(
                        &store.channels.accounts,
                        &channel_id,
                        &fp,
                        Some(&account_id_owned),
                    ) {
                        anyhow::bail!("{}: {}", DUPLICATE_CREDENTIAL_ERROR_PREFIX, existing.label);
                    }
                }
            }

            let account = &mut store.channels.accounts[idx];
            let was_enabled = account.enabled;

            if let Some(l) = params.label {
                account.label = l;
            }
            if let Some(e) = params.enabled {
                account.enabled = e;
            }
            if let Some(aid) = params.agent_id {
                account.agent_id = if aid.is_empty() { None } else { Some(aid) };
            }
            if let Some(aat) = params.auto_approve_tools {
                account.auto_approve_tools = aat;
            }
            if let Some(nse) = params.notify_session_eviction {
                account.notify_session_eviction = nse;
            }
            if let Some(ns) = params.notify_startup {
                account.notify_startup = ns;
            }
            if let Some(c) = params.credentials {
                account.credentials = c;
            }
            if let Some(mut s) = params.settings {
                // WS8: `kbAccessChats` (per-group KB confirmations) is owned by
                // the in-chat `/kb` command via `mutate_config`, NOT by this
                // dialog. The account-edit dialog ships a full settings snapshot
                // captured at open time, so blindly replacing would clobber
                // confirmations changed in-chat meanwhile. Preserve the current
                // on-disk value (and drop any stale copy the caller sent).
                preserve_kb_access_chats(&mut s, &account.settings);
                apply_task_managers(&mut s, &account.settings)?;
                account.settings = s;
            }
            if let Some(sec) = params.security {
                account.security = sec;
            }

            Ok((was_enabled, account.clone()))
        },
    )
    .await;
    if let Some(bot_id) = telegram_bot {
        crate::personal_assistant_im::finish_ordinary_bot_reservation(
            account_id,
            bot_id,
            saved.is_ok(),
        )
        .await?;
    }
    let (was_enabled, updated) = saved?;

    // Persistence is the boundary: after this point attach re-reads the
    // account as disabled and safely resolves queued work GUI-only. Notify
    // before stopping the worker so a slow plugin shutdown cannot strand the
    // readiness-only queue. A direct/manual stop never reaches this branch.
    if persisted_change_makes_delivery_surface_absent(Some(was_enabled), Some(updated.enabled)) {
        ha_core::channel_hooks::notify_delivery_surface_state_changed(account_id);
    }

    if let Some(registry) = ha_core::get_channel_registry() {
        if was_enabled && !updated.enabled {
            let _ = registry.stop_account(account_id).await;
        } else if updated.enabled {
            // start_account on a fresh enable, restart_account when already running.
            let result = if was_enabled {
                registry.restart_account(&updated).await
            } else {
                registry.start_account(&updated).await
            };
            if let Err(e) = result {
                super::start_watchdog::register_failure(&updated, &e).await;
                return Err(anyhow!("Failed to start account: {}", e));
            }
        }
    }

    Ok(())
}

/// Toggle `settings.autoTranscribeVoice` on a single account. Returns the
/// previous value so callers can short-circuit "no change". Purely behavioural
/// — no channel restart needed, hence sync `mutate_config` (not `_async`).
pub fn set_account_auto_transcribe_voice(
    account_id: &str,
    on: bool,
    source: &'static str,
) -> Result<bool> {
    let account_id = account_id.to_string();
    ha_core::config::mutate_config(("channels.auto_transcribe", source), move |store| {
        let Some(account) = store
            .channels
            .accounts
            .iter_mut()
            .find(|a| a.id == account_id)
        else {
            anyhow::bail!("Account '{}' not found", account_id);
        };
        let was = account.auto_transcribe_voice();
        account.set_auto_transcribe_voice(on);
        Ok(was)
    })
}

/// Stop, unregister, and clean up a channel account. For WeChat accounts this
/// also removes the persisted iLink state on disk.
pub async fn remove_account(account_id: &str) -> Result<()> {
    let is_telegram = ha_core::config::cached_config()
        .channels
        .find_account(account_id)
        .is_some_and(|account| account.channel_id == ChannelId::Telegram);
    let _telegram_guard = if is_telegram {
        Some(crate::personal_assistant_im::configuration_guard().await?)
    } else {
        None
    };
    if let Some(registry) = ha_core::get_channel_registry() {
        let _ = registry.stop_account(account_id).await;
    }

    let account_id_owned = account_id.to_string();
    let removed_account = ha_core::config::mutate_config_async(
        ("channels.remove", "channel.accounts"),
        move |store| {
            let removed = store
                .channels
                .find_account(&account_id_owned)
                .map(|a| (a.channel_id.clone(), a.enabled));
            store.channels.accounts.retain(|a| a.id != account_id_owned);
            Ok(removed)
        },
    )
    .await?;
    if is_telegram {
        if let Some(db) = ha_core::get_session_db() {
            let id = account_id.to_owned();
            db.run(move |db| db.release_telegram_bot_account(&id))
                .await?;
        }
    }

    // The config no longer exposes this delivery surface. Emit before
    // best-effort provider-specific cleanup so a cleanup error cannot strand
    // work that was parked while the account still existed and was enabled.
    if persisted_change_makes_delivery_surface_absent(
        removed_account.as_ref().map(|(_, enabled)| *enabled),
        None,
    ) {
        ha_core::channel_hooks::notify_delivery_surface_state_changed(account_id);
    }

    if matches!(
        removed_account.as_ref().map(|(channel_id, _)| channel_id),
        Some(ChannelId::WeChat)
    ) {
        super::wechat::clear_persisted_account_state(account_id).map_err(|e| anyhow!("{}", e))?;
    }

    // §8: flag any cron delivery targets pointing at the now-removed account as
    // stale so the GUI marks them (the next run would otherwise just skip + warn,
    // leaving the UI showing a target that can never deliver). Best-effort.
    if let Some(cron_db) = ha_core::globals::get_cron_db() {
        match cron_db.mark_account_delivery_targets_stale(account_id) {
            Ok(touched) if touched > 0 => app_info!(
                "cron",
                "delivery",
                "marked delivery targets stale in {} cron job(s) after removing account '{}'",
                touched,
                account_id
            ),
            Ok(_) => {}
            Err(e) => app_warn!(
                "channel",
                "accounts",
                "failed to mark cron delivery targets stale for removed account '{}': {}",
                account_id,
                e
            ),
        }
    }

    Ok(())
}

/// An unrelated settings save must never reinstate a revoked task manager.
/// Only the owner editor supplies a changed list and its expected prior value.
fn apply_task_managers(
    settings: &mut serde_json::Value,
    current: &serde_json::Value,
) -> Result<()> {
    use ha_core::channel::types::SETTINGS_KEY_TASK_MANAGER_IDS as KEY;
    let Some(fields) = settings.as_object_mut() else {
        return Ok(());
    };
    let expected = fields.remove("expectedTaskManagerIds");
    let old = current.get(KEY);
    if let Some(expected) = expected {
        let empty = serde_json::json!([]);
        if &expected != old.unwrap_or(&empty) {
            return Err(anyhow!("Task managers changed. Reopen the account editor."));
        }
        let valid = fields
            .get(KEY)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|ids| {
                ids.iter().all(|id| {
                    id.as_str().is_some_and(|s| {
                        !s.is_empty()
                            && s.trim() == s
                            && s != "*"
                            && !s.chars().any(char::is_control)
                    })
                })
            });
        anyhow::ensure!(valid, "Invalid task manager IDs");
    } else if let Some(old) = old {
        fields.insert(KEY.into(), old.clone());
    } else {
        fields.remove(KEY);
    }
    Ok(())
}

/// WS8: overwrite `new_settings`' `kbAccessChats` with the on-disk value. The
/// per-group KB-access confirmation list is owned by the in-chat `/kb` command
/// (via `mutate_config`), not the account-edit dialog, so a stale dialog snapshot
/// must never clobber it. No-op when `new_settings` is not a JSON object (the
/// dialog always sends an object).
fn preserve_kb_access_chats(new_settings: &mut serde_json::Value, on_disk: &serde_json::Value) {
    use ha_core::channel::types::SETTINGS_KEY_KB_ACCESS_CHATS;
    let existing = on_disk.get(SETTINGS_KEY_KB_ACCESS_CHATS).cloned();
    if let Some(obj) = new_settings.as_object_mut() {
        match existing {
            Some(v) => {
                obj.insert(SETTINGS_KEY_KB_ACCESS_CHATS.to_string(), v);
            }
            None => {
                obj.remove(SETTINGS_KEY_KB_ACCESS_CHATS);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unrelated_saves_cannot_restore_revoked_task_managers() {
        let mut stale = json!({"taskManagerIds": ["old"], "imReplyMode":"split"});
        let current = json!({"taskManagerIds":[]});
        apply_task_managers(&mut stale, &current).unwrap();
        assert_eq!(stale, json!({"taskManagerIds":[], "imReplyMode":"split"}));
        let mut patch = json!({"taskManagerIds":["new"], "expectedTaskManagerIds":["old"]});
        assert!(apply_task_managers(&mut patch, &current).is_err());
        let mut patch = json!({"taskManagerIds":["new"], "expectedTaskManagerIds":[]});
        apply_task_managers(&mut patch, &current).unwrap();
        assert_eq!(patch, json!({"taskManagerIds":["new"]}));
        let mut wildcard = json!({"taskManagerIds":["*"], "expectedTaskManagerIds":[]});
        assert!(apply_task_managers(&mut wildcard, &current).is_err());
    }

    #[test]
    fn only_persisted_absence_rechecks_a_parked_delivery_surface() {
        assert!(persisted_change_makes_delivery_surface_absent(
            Some(true),
            Some(false)
        ));
        assert!(persisted_change_makes_delivery_surface_absent(
            Some(true),
            None
        ));
        assert!(persisted_change_makes_delivery_surface_absent(
            Some(false),
            None
        ));

        // Enabling waits for start_account success; an enabled manual stop is
        // not a persisted absence and must remain Unavailable.
        assert!(!persisted_change_makes_delivery_surface_absent(
            Some(false),
            Some(true)
        ));
        assert!(!persisted_change_makes_delivery_surface_absent(
            Some(true),
            Some(true)
        ));
        assert!(!persisted_change_makes_delivery_surface_absent(None, None));
    }

    #[test]
    fn preserves_on_disk_kb_access_chats_over_stale_snapshot() {
        // Dialog snapshot has a stale (e.g. empty) list; on-disk has confirmations
        // added in-chat meanwhile → the on-disk value wins.
        let mut dialog = json!({ "imReplyMode": "split", "kbAccessChats": [] });
        let on_disk = json!({ "kbAccessChats": ["g1", "g2"], "kbAccessOptIn": true });
        preserve_kb_access_chats(&mut dialog, &on_disk);
        assert_eq!(dialog["kbAccessChats"], json!(["g1", "g2"]));
        // Dialog-owned fields are untouched.
        assert_eq!(dialog["imReplyMode"], "split");
    }

    #[test]
    fn drops_chats_when_absent_on_disk() {
        // On-disk has no confirmations → a stale dialog copy is removed entirely.
        let mut dialog = json!({ "kbAccessChats": ["stale"], "kbAccessOptIn": false });
        let on_disk = json!({ "kbAccessOptIn": false });
        preserve_kb_access_chats(&mut dialog, &on_disk);
        assert!(dialog.get("kbAccessChats").is_none());
    }

    #[test]
    fn noop_on_non_object_settings() {
        let mut dialog = json!("not-an-object");
        let on_disk = json!({ "kbAccessChats": ["g1"] });
        preserve_kb_access_chats(&mut dialog, &on_disk);
        assert_eq!(dialog, json!("not-an-object"));
    }
}
