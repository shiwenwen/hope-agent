use serde_json::Value;
use uuid::Uuid;

// Normalize the compact and the original act/menu forms BEFORE permission
// resolution. Do not drop coordinates, modifiers, or other conflicting input:
// the destination schema below will reject it rather than change its meaning.
pub(crate) fn route(args: &Value, action: &str) -> Option<Value> {
    if args["foreground"] == true {
        return None;
    }
    let op = match args.get("op") {
        None => None,
        Some(value) => Some(value.as_str()?),
    };
    let mapped = match (action, op) {
        ("act", Some(op @ ("click" | "scroll" | "set_value" | "type" | "press" | "hotkey"))) => op,
        ("act", None) => "click",
        ("menu", Some("click")) => "menu",
        ("menu", None | Some("list")) => "menu_list",
        _ => return None,
    };
    let mut obj = args.as_object()?.clone();
    if let Some(target) = obj.remove("target") {
        for (key, value) in target.as_object()? {
            let key = match key.as_str() {
                "bundleId" | "windowTitle" => key.as_str(),
                "elementId" if matches!(mapped, "set_value" | "type" | "press") => "fieldId",
                "elementId" => "controlId",
                "text" if mapped == "click" => "controlLabel",
                _ => return None,
            };
            if obj.insert(key.to_owned(), value.clone()).is_some() {
                return None;
            }
        }
    }
    if !obj.contains_key("bundleId") || !obj.contains_key("windowTitle") {
        return None;
    }
    if action == "menu" && obj.get("scope").and_then(Value::as_str) == Some("app") {
        obj.remove("scope");
    }
    obj.insert("action".into(), "background".into());
    obj.insert("op".into(), mapped.into());
    Some(Value::Object(obj))
}

pub(super) enum Change {
    Text(String),
    Edit(super::editing::Edit),
    Click(String),
    VisualClick(String, super::VisualMethod),
    Scroll {
        direction: String,
        amount: f64,
    },
    Menu {
        path: Vec<String>,
        keys: Option<Vec<String>>,
    },
}

pub(super) enum Operation {
    Inspect,
    MenuList(Vec<String>),
    VisualFind(String),
    Apply {
        id: String,
        change: Change,
        expect: Option<String>,
    },
}

pub(crate) struct Request {
    pub(super) bundle_id: String,
    pub(super) window_title: String,
    pub(super) operation: Operation,
}

impl Request {
    pub(crate) fn parse(args: &Value) -> Result<Self, String> {
        let text = |key: &str, limit| {
            args.get(key)
                .and_then(Value::as_str)
                .filter(|s| valid(s, limit))
                .map(str::to_owned)
                .ok_or_else(|| format!("Expected non-blank {key} (at most {limit} UTF-8 bytes)."))
        };
        let bundle_id = text("bundleId", 255)?;
        let window_title = text("windowTitle", 4096)?;
        if !bundle_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
        {
            return Err("Use the exact bundleId of a running application.".into());
        }
        let op = args["op"].as_str().unwrap_or("");
        let keys: &[&str] = match op {
            "inspect" => &[],
            "menu_list" => &["path"],
            "set_value" => &["fieldId", "value"],
            "type" => &["fieldId", "text", "insertAt", "rewritePlainText"],
            "press" => &["fieldId", "key"],
            "click" => &["controlId", "controlLabel", "expectLabel"],
            "visual_click" => &["controlId", "controlLabel", "visualMethod", "expectLabel"],
            "visual_find" => &["controlLabel"],
            "scroll" => &["controlId", "direction", "amount"],
            "menu" => &["controlId", "path", "expectLabel"],
            "hotkey" => &["controlId", "path", "keys", "expectLabel"],
            _ => {
                return Err(concat!(
                    "Use inspect, set_value, type, press, click, scroll, menu_list, ",
                    "menu, hotkey, visual_find or visual_click."
                )
                .into())
            }
        };
        if !args.as_object().is_some_and(|o| {
            o.iter().all(|(k, v)| {
                v.is_null()
                    || matches!(k.as_str(), "action" | "op" | "bundleId" | "windowTitle")
                    || keys.contains(&k.as_str())
                    || (k == "foreground" && v == false)
            })
        }) {
            return Err(
                "Conflicting parameters for background operation. No foreground fallback.".into(),
            );
        }
        let operation = match op {
            "inspect" => Operation::Inspect,
            "menu_list" => Operation::MenuList(menu_path(&args["path"], false)?),
            "visual_find" => Operation::VisualFind(text("controlLabel", 256)?),
            _ => {
                let key = if matches!(op, "set_value" | "type" | "press") {
                    "fieldId"
                } else {
                    "controlId"
                };
                let id = text(key, 48)?;
                if id
                    .strip_prefix("bg_")
                    .is_none_or(|s| Uuid::parse_str(s).is_err())
                {
                    return Err(format!(
                        "Use the {key} from the latest background inspection."
                    ));
                }
                let change = match op {
                    "set_value" => Change::Text(text("value", 200_000)?),
                    "type" | "press" => Change::Edit(super::editing::Edit::parse(args, op)?),
                    "click" => Change::Click(text("controlLabel", 256)?),
                    "visual_click" => Change::VisualClick(
                        text("controlLabel", 256)?,
                        match args["visualMethod"].as_str() {
                            Some("ax_press") => super::VisualMethod::AxPress,
                            Some("window_event") => super::VisualMethod::WindowEvent,
                            _ => {
                                return Err(
                                    "Use the exact visualMethod returned by visual_find.".into()
                                )
                            }
                        },
                    ),
                    "menu" | "hotkey" => Change::Menu {
                        path: menu_path(&args["path"], true)?,
                        keys: (op == "hotkey")
                            .then(|| shortcut(&args["keys"]))
                            .transpose()?,
                    },
                    "scroll" => {
                        let direction = text("direction", 5)?;
                        if !matches!(direction.as_str(), "left" | "right" | "up" | "down") {
                            return Err("Scroll direction must be up, down, left or right.".into());
                        }
                        let amount = if args["amount"].is_null() {
                            0.2
                        } else {
                            args["amount"]
                                .as_f64()
                                .filter(|a| *a > 0.0 && *a <= 1.0)
                                .ok_or("Scroll amount must be a fraction in (0, 1].")?
                        };
                        Change::Scroll { direction, amount }
                    }
                    _ => unreachable!(),
                };
                let expect = (!args["expectLabel"].is_null())
                    .then(|| text("expectLabel", 256))
                    .transpose()?;
                if matches!(
                    change,
                    Change::VisualClick(_, super::VisualMethod::WindowEvent)
                ) && expect.is_none()
                {
                    return Err("A window event needs an expectLabel for a new visible result. No click sent.".into());
                }
                Operation::Apply { id, change, expect }
            }
        };
        Ok(Self {
            bundle_id,
            window_title,
            operation,
        })
    }
}

// Menu shortcuts are exact, canonical chords from the last menu_list. They
// never go through the keyboard, even when no matching command is available.
fn shortcut(value: &Value) -> Result<Vec<String>, String> {
    let error = "Use the keys returned by menu_list, in the same order.";
    let parts = value
        .as_array()
        .filter(|v| (2..=5).contains(&v.len()))
        .ok_or(error)?;
    let mut keys = Vec::with_capacity(parts.len());
    for part in parts {
        let key = part
            .as_str()
            .filter(|s| valid(s, 8) && s.is_ascii())
            .ok_or(error)?;
        keys.push(key.to_ascii_lowercase());
    }
    let (key, modifiers) = keys.split_last().ok_or(error)?;
    if key.len() != 1
        || !key.as_bytes()[0].is_ascii_graphic()
        || modifiers[0] != "cmd"
        || !modifiers
            .iter()
            .all(|s| matches!(s.as_str(), "cmd" | "ctrl" | "alt" | "shift"))
        || super::controls::clipboard_chord(key)
    {
        return Err(error.into());
    }
    Ok(keys)
}

pub(super) fn valid(s: &str, limit: usize) -> bool {
    s.len() <= limit && !s.trim().is_empty() && !s.contains('\0')
}

fn menu_path(value: &Value, leaf: bool) -> Result<Vec<String>, String> {
    if !leaf && value.is_null() {
        return Ok(Vec::new());
    }
    let items = value
        .as_array()
        .ok_or("Expected a menu path of exact titles.")?;
    if items.len() > if leaf { 8 } else { 7 } || (leaf && items.len() < 2) {
        return Err("Choose a menu and its leaf item, at most 8 levels.".into());
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|s| valid(s, 256))
                .map(str::to_owned)
                .ok_or_else(|| "Invalid menu title.".to_owned())
        })
        .collect()
}
