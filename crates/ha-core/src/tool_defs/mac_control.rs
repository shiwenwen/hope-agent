//! mac_control 下沉类型与纯函数（阶段 3：随审批/执行层安全逻辑留 kernel）。
//!
//! `MacControlFocusAnchor`：审批弹窗前后焦点保护的快照类型（execution.rs 持有
//! 跨 await 的 Option<Anchor>，类型必须在 kernel）；
//! `normalize_perform_ax_action`：AX 动作规范化——permission engine 的
//! dangerous 判定消费（审批分类代码不外迁红线）。ha-mac 原路径再导出。

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MacControlFocusAnchor {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub name: Option<String>,
    pub focused_window_id: Option<String>,
    pub focused_window_title: Option<String>,
}

pub fn normalize_perform_ax_action(action: &str) -> Option<String> {
    let action = action.trim();
    if action.is_empty() {
        return None;
    }
    if action.len() > 128
        || !action
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    let canonical = match action.to_ascii_lowercase().as_str() {
        "press" | "axpress" => Some("AXPress"),
        "show_menu" | "showmenu" | "axshowmenu" => Some("AXShowMenu"),
        "confirm" | "axconfirm" => Some("AXConfirm"),
        "cancel" | "axcancel" => Some("AXCancel"),
        "increment" | "axincrement" => Some("AXIncrement"),
        "decrement" | "axdecrement" => Some("AXDecrement"),
        "pick" | "axpick" => Some("AXPick"),
        "raise" | "axraise" => Some("AXRaise"),
        "show_default_ui" | "showdefaultui" | "axshowdefaultui" => Some("AXShowDefaultUI"),
        "show_alternate_ui" | "showalternateui" | "axshowalternateui" => Some("AXShowAlternateUI"),
        _ => None,
    };
    Some(canonical.unwrap_or(action).to_string())
}

/// The model may request foreground operation, but the flag is never itself
/// user consent. Its only effect is to enter the per-call approval path.
pub fn mac_requires_foreground(args: &serde_json::Value) -> bool {
    let op = args.get("op").and_then(serde_json::Value::as_str);
    match args.get("action").and_then(serde_json::Value::as_str) {
        Some("act") => op != Some("dry_run"),
        Some("apps") => matches!(op, Some("activate" | "launch" | "quit")),
        Some("windows" | "spaces" | "dock") => !matches!(op, None | Some("list")),
        Some("dialog") => !matches!(op, None | Some("inspect" | "list")),
        Some("clipboard") => matches!(op, Some("set" | "clear")),
        Some("menu") => op == Some("click"),
        _ => false,
    }
}

/// Buttons and menu items can commit arbitrary application actions. Treat
/// them as strict even if an opaque control ID or a misleading label is used.
pub fn mac_explicit_approval(args: &serde_json::Value) -> bool {
    (mac_requires_foreground(args) && args["foreground"] == true)
        || (args["action"] == "background"
            && matches!(
                args["op"].as_str(),
                Some("click" | "menu" | "hotkey" | "type" | "press" | "visual_click")
            ))
}
