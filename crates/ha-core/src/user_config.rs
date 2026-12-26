use anyhow::Result;
use chrono::Datelike;
use serde::{Deserialize, Serialize};

use crate::paths;

// ── Server Mode Tags ─────────────────────────────────────────────

/// `UserConfig::server_mode` value when this install runs its own embedded
/// HTTP server (or no server at all). This is the default — `None` and
/// this string are equivalent at the consumer side.
pub const SERVER_MODE_EMBEDDED: &str = "embedded";

/// `UserConfig::server_mode` value when this install routes through a
/// separate `hope-agent server` running elsewhere. The frontend
/// transport / Web GUI / desktop shell all switch to remote mode when
/// they see this.
pub const SERVER_MODE_REMOTE: &str = "remote";

// ── User Config ──────────────────────────────────────────────────

/// Global user configuration, shared across all Agents.
/// Stored at ~/.hope-agent/user.json
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserConfig {
    /// User's display name / nickname
    #[serde(default)]
    pub name: Option<String>,

    /// Avatar: file path or URL
    #[serde(default)]
    pub avatar: Option<String>,

    /// Gender: "male", "female", or custom text
    #[serde(default)]
    pub gender: Option<String>,

    /// Birthday in "YYYY-MM-DD" format
    #[serde(default)]
    pub birthday: Option<String>,

    /// Role description, e.g. "全栈开发者"
    #[serde(default)]
    pub role: Option<String>,

    /// IANA timezone, e.g. "Asia/Shanghai"
    #[serde(default)]
    pub timezone: Option<String>,

    /// Preferred language, e.g. "zh-CN", "en"
    #[serde(default)]
    pub language: Option<String>,

    /// AI experience level: "expert", "intermediate", "beginner"
    #[serde(default)]
    pub ai_experience: Option<String>,

    /// Response style: "concise", "detailed", or custom text
    #[serde(default)]
    pub response_style: Option<String>,

    /// Free-form extra info the user wants the AI to know
    #[serde(default)]
    pub custom_info: Option<String>,

    // ── Chat behavior settings ──
    /// Whether pending messages auto-send after reply finishes (default: false)
    #[serde(default)]
    pub auto_send_pending: bool,

    /// Whether thinking blocks auto-expand in chat bubbles (default: true)
    #[serde(default = "crate::default_true")]
    pub auto_expand_thinking: bool,

    /// Whether completed chat turns collapse their intermediate assistant steps (default: true)
    #[serde(default = "crate::default_true")]
    pub auto_collapse_completed_turns: bool,

    /// Whether the model may add interactive elements to main-chat answers.
    #[serde(default = "crate::default_true")]
    pub visual_answers: bool,

    /// Whether Enter sends the current message. When disabled, Enter inserts a
    /// newline and Ctrl+Enter sends instead (default: true).
    #[serde(default = "crate::default_true")]
    pub enter_to_send: bool,

    /// Preferred chat rendering mode: "bubble" or "timeline".
    #[serde(default)]
    pub chat_display_mode: Option<String>,

    // ── Weather / Location settings ──
    // ── Server mode settings ──
    /// Server mode: [`SERVER_MODE_EMBEDDED`] (default) or [`SERVER_MODE_REMOTE`].
    /// Stored as `Option<String>` to preserve `None` semantics on disk
    /// (older configs without the field default to embedded).
    #[serde(default)]
    pub server_mode: Option<String>,

    /// Remote server URL, e.g. "http://192.168.1.100:8420"
    #[serde(default)]
    pub remote_server_url: Option<String>,

    /// API key for authenticating with a remote server
    #[serde(default)]
    pub remote_api_key: Option<String>,

    /// Whether to expose weather observations in the dynamic environment-data
    /// lane (default: true).
    #[serde(default = "crate::default_true")]
    pub weather_enabled: bool,

    /// City name for weather lookup
    #[serde(default)]
    pub weather_city: Option<String>,

    /// Latitude for weather lookup
    #[serde(default)]
    pub weather_latitude: Option<f64>,

    /// Longitude for weather lookup
    #[serde(default)]
    pub weather_longitude: Option<f64>,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            name: None,
            avatar: None,
            gender: None,
            birthday: None,
            role: None,
            timezone: None,
            language: None,
            ai_experience: None,
            response_style: None,
            custom_info: None,
            auto_send_pending: false,
            auto_expand_thinking: true,
            auto_collapse_completed_turns: true,
            visual_answers: true,
            enter_to_send: true,
            chat_display_mode: None,
            server_mode: None,
            remote_server_url: None,
            remote_api_key: None,
            weather_enabled: true,
            weather_city: None,
            weather_latitude: None,
            weather_longitude: None,
        }
    }
}

// ── Persistence ──────────────────────────────────────────────────

/// Load user config from ~/.hope-agent/user.json
/// Returns default if file doesn't exist.
pub fn load_user_config() -> Result<UserConfig> {
    let path = paths::user_config_path()?;
    if !path.exists() {
        return Ok(UserConfig::default());
    }
    let data = std::fs::read_to_string(&path)?;
    let config: UserConfig = serde_json::from_str(&data)?;
    Ok(config)
}

/// Save user config to ~/.hope-agent/user.json with credential-grade atomic
/// publication, then notify active clients exactly once for a published state.
pub fn save_user_config_to_disk(config: &UserConfig) -> Result<()> {
    let path = paths::user_config_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Autosave the pre-change file so every settings edit is rollback-able.
    crate::backup::snapshot_before_write(&path, "user");

    let data = serde_json::to_string_pretty(config)?;
    let outcome = crate::platform::write_secure_file_outcome(&path, data.as_bytes());
    complete_user_config_write(outcome, || {
        if let Some(bus) = crate::get_event_bus() {
            bus.emit("config:changed", serde_json::json!({ "category": "user" }));
        }
    })
}

fn complete_user_config_write(
    outcome: crate::platform::SecureWriteOutcome,
    notify_changed: impl FnOnce(),
) -> Result<()> {
    let durability_warning = match outcome {
        crate::platform::SecureWriteOutcome::Durable => None,
        crate::platform::SecureWriteOutcome::PublishedButNotDurable(error) => Some(error),
        crate::platform::SecureWriteOutcome::NotPublished(error) => return Err(error.into()),
    };
    notify_changed();
    if let Some(error) = durability_warning {
        crate::app_warn!(
            "config",
            "save_user_config",
            "User config was published, but its final durability barrier failed; \
             clients were notified for the published state: {}",
            error
        );
    }
    Ok(())
}

// ── System Prompt Context ────────────────────────────────────────

/// Helper: push a line if value is non-empty
fn push_if(lines: &mut Vec<String>, label: &str, val: &Option<String>) {
    if let Some(v) = val {
        if !v.is_empty() {
            lines.push(format!("- {}: {}", label, v));
        }
    }
}

/// Build a user context section for injection into the system prompt.
/// Returns None if no meaningful user info is configured.
pub fn build_user_context(config: &UserConfig) -> Option<String> {
    let mut lines = Vec::new();

    push_if(&mut lines, "Name", &config.name);
    push_if(&mut lines, "Gender", &config.gender);
    if let Some(birthday) = &config.birthday {
        if !birthday.is_empty() {
            lines.push(format!("- Birthday: {}", birthday));
            // Calculate age from birthday
            if let Ok(bd) = chrono::NaiveDate::parse_from_str(birthday, "%Y-%m-%d") {
                let today = chrono::Local::now().date_naive();
                let mut age = today.year() - bd.year();
                if today.ordinal() < bd.ordinal() {
                    age -= 1;
                }
                if age >= 0 {
                    lines.push(format!("- Age: {}", age));
                }
                // Check if today is their birthday
                if today.month() == bd.month() && today.day() == bd.day() {
                    lines.push("- 🎂 Today is the user's birthday! Feel free to wish them a happy birthday warmly.".to_string());
                }
            }
        }
    }
    push_if(&mut lines, "Role", &config.role);
    push_if(&mut lines, "AI experience level", &config.ai_experience);
    if let Some(code) = config
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let name = language_display_name(code);
        lines.push(format!(
            "- Preferred language: {name} ({code}) — reply in this language unless the user explicitly switches"
        ));
    }
    push_if(&mut lines, "Timezone", &config.timezone);
    push_if(&mut lines, "Response style", &config.response_style);

    if let Some(info) = &config.custom_info {
        if !info.is_empty() {
            lines.push(format!("- Additional info: {}", info));
        }
    }

    if lines.is_empty() {
        None
    } else {
        Some(format!("# User\n\n{}", lines.join("\n")))
    }
}

/// Map a language code (e.g. "zh-CN") to its native display name.
fn language_display_name(code: &str) -> &str {
    match code {
        "zh-CN" => "简体中文",
        "zh-TW" => "繁體中文",
        "en" => "English",
        "ja" => "日本語",
        "ko" => "한국어",
        "es" => "Español",
        "pt" => "Português",
        "ru" => "Русский",
        "ar" => "العربية",
        "tr" => "Türkçe",
        "vi" => "Tiếng Việt",
        "ms" => "Bahasa Melayu",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{complete_user_config_write, UserConfig};

    #[test]
    fn default_keeps_default_on_chat_preferences_enabled() {
        let config = UserConfig::default();

        assert!(config.auto_expand_thinking);
        assert!(config.auto_collapse_completed_turns);
        assert!(config.enter_to_send);
        assert!(config.weather_enabled);
    }

    #[test]
    fn serde_missing_default_on_preferences_stay_enabled() {
        let config: UserConfig = serde_json::from_str("{}").unwrap();

        assert!(config.auto_expand_thinking);
        assert!(config.auto_collapse_completed_turns);
        assert!(config.enter_to_send);
        assert!(config.weather_enabled);
    }

    #[test]
    fn published_but_not_durable_user_config_notifies_exactly_once() {
        let notifications = AtomicUsize::new(0);
        complete_user_config_write(
            crate::platform::SecureWriteOutcome::PublishedButNotDurable(std::io::Error::other(
                "injected parent sync failure",
            )),
            || {
                notifications.fetch_add(1, Ordering::SeqCst);
            },
        )
        .expect("published user config is a logical commit");

        assert_eq!(notifications.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unpublished_user_config_does_not_notify() {
        let notifications = AtomicUsize::new(0);
        let error = complete_user_config_write(
            crate::platform::SecureWriteOutcome::NotPublished(std::io::Error::other(
                "injected pre-publication failure",
            )),
            || {
                notifications.fetch_add(1, Ordering::SeqCst);
            },
        )
        .expect_err("unpublished user config must fail");

        assert!(error.to_string().contains("pre-publication"));
        assert_eq!(notifications.load(Ordering::SeqCst), 0);
    }
}
