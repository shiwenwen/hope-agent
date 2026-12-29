//! Editing an inactive window must never synthesize keystrokes. AX uses
//! UTF-16 offsets. Compute movements and deletions at grapheme boundaries.
use super::*;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Selection {
    pub start: usize,
    pub length: usize,
}

#[derive(Clone, Copy)]
pub(super) enum InsertAt {
    Selection,
    Start,
    End,
}

pub(super) enum Edit {
    Type {
        text: String,
        at: InsertAt,
        rewrite_plain_text: bool,
    },
    Replace(String),
    Press(String),
}

const UNSUPPORTED: &str =
    "This field cannot perform the requested background edit safely. No keys were sent.";
const KEY_ERROR: &str =
    "Use one field key: left, right, home, end, select_all, backspace, delete or enter.";

impl Edit {
    pub(super) fn parse(args: &Value, op: &str) -> Result<Self, String> {
        if op == "type" {
            // Whitespace is real input. Never trim it or interpret escapes.
            let text = args["text"]
                .as_str()
                .filter(|t| !t.is_empty() && t.len() <= 200_000 && !t.contains('\0'))
                .ok_or("Expected text of 1–200000 UTF-8 bytes.")?
                .to_owned();
            let at = match &args["insertAt"] {
                Value::Null => InsertAt::Selection,
                Value::String(s) if s == "selection" => InsertAt::Selection,
                Value::String(s) if s == "start" => InsertAt::Start,
                Value::String(s) if s == "end" => InsertAt::End,
                _ => return Err("Use insertAt selection, start or end.".into()),
            };
            let rewrite_plain_text = match args["rewritePlainText"] {
                Value::Bool(b) => b,
                Value::Null => false,
                _ => return Err("rewritePlainText must be boolean.".into()),
            };
            if rewrite_plain_text && !matches!(at, InsertAt::End) {
                return Err("A plain text rewrite requires insertAt=end.".into());
            }
            return Ok(Self::Type {
                text,
                at,
                rewrite_plain_text,
            });
        }
        let key = args["key"].as_str().ok_or(KEY_ERROR)?.to_ascii_lowercase();
        if !matches!(
            key.as_str(),
            "left" | "right" | "home" | "end" | "select_all" | "backspace" | "delete" | "enter"
        ) {
            return Err(KEY_ERROR.into());
        }
        Ok(Self::Press(key))
    }
}

struct Plan<'a> {
    range: Selection,
    replacement: Option<&'a str>,
    expected: String,
}

impl Selection {
    fn caret(start: usize) -> Self {
        Self { start, length: 0 }
    }
}

fn plan<'a>(field: &TextField, edit: &'a Edit) -> Result<Plan<'a>, String> {
    let original = &field.value;
    let mut boundaries = vec![(0usize, 0usize)];
    let mut total = 0;
    for (start, g) in original.grapheme_indices(true) {
        total += g.encode_utf16().count();
        boundaries.push((total, start + g.len()));
    }
    let index = |offset| {
        boundaries
            .binary_search_by_key(&offset, |b| b.0)
            .map_err(|_| UNSUPPORTED)
    };
    let (range, replacement) = match edit {
        Edit::Replace(value) => (
            Selection {
                start: 0,
                length: total,
            },
            Some(value.as_str()),
        ),
        Edit::Type {
            at,
            text,
            rewrite_plain_text,
        } => {
            if field.web_field != *rewrite_plain_text {
                return Err("For a plain web field use insertAt=end with rewritePlainText=true only if replacing its plain value is acceptable. Never rewrite rich content.".into());
            }
            if field.role != "AXTextArea" && text.contains(['\r', '\n']) {
                return Err(UNSUPPORTED.into());
            }
            let range = match at {
                InsertAt::Selection => field.selection.ok_or(UNSUPPORTED)?,
                InsertAt::Start => Selection::caret(0),
                InsertAt::End => Selection::caret(total),
            };
            (range, Some(text.as_str()))
        }
        Edit::Press(key) => {
            let selection = field.selection.ok_or(UNSUPPORTED)?;
            let start = selection.start;
            let end = start.checked_add(selection.length).ok_or(UNSUPPORTED)?;
            let left = boundaries[index(start)?.saturating_sub(1)].0;
            let right = boundaries[(index(end)? + 1).min(boundaries.len() - 1)].0;
            match key.as_str() {
                "select_all" => (
                    Selection {
                        start: 0,
                        length: total,
                    },
                    None,
                ),
                "home" => (Selection::caret(0), None),
                "end" => (Selection::caret(total), None),
                "left" => (
                    Selection::caret(if start == end { left } else { start }),
                    None,
                ),
                "right" => (
                    Selection::caret(if start == end { right } else { end }),
                    None,
                ),
                "backspace" | "delete" if start != end => (selection, Some("")),
                "backspace" => (
                    Selection {
                        start: left,
                        length: start - left,
                    },
                    Some(""),
                ),
                "delete" => (
                    Selection {
                        start,
                        length: right - start,
                    },
                    Some(""),
                ),
                "enter" if field.role == "AXTextArea" => (selection, Some("\n")),
                _ => return Err(UNSUPPORTED.into()),
            }
        }
    };
    let mut expected = original.clone();
    if let Some(text) = replacement {
        let end = range.start.checked_add(range.length).ok_or(UNSUPPORTED)?;
        let from = boundaries[index(range.start)?].1;
        let to = boundaries[index(end)?].1;
        if original.len() - (to - from) + text.len() > 200_000 {
            return Err(UNSUPPORTED.into());
        }
        expected.replace_range(from..to, text);
    }
    Ok(Plan {
        range,
        replacement,
        expected,
    })
}

impl<D: Desktop> Controller<D> {
    pub(super) fn edit_field(
        &self,
        s: &Inspection<D::Node>,
        binding: &Binding<D::Node>,
        edit: &Edit,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Outcome, String> {
        let el = &binding.element;
        let field = self.desktop.read(&s.window, el).ok_or(STALE)?;
        if self.hashes.hash_one(&field) != binding.fingerprint {
            return Err(STALE.into());
        }
        let Plan {
            range,
            replacement,
            expected,
        } = plan(&field, edit)?;
        if field.web_field
            && (field.selection.is_none()
                || replacement.is_some() && matches!(edit, Edit::Press(_)))
        {
            return Err(UNSUPPORTED.into());
        }
        if field.web_field {
            self.desktop.check_application_window(&s.window)?;
        }
        let mut expected_field = field;
        let focus = self.desktop.foreground_excluding(&s.window)?;
        let current = |before: &TextField| {
            if stopped()
                || s.created.elapsed() >= LIFETIME
                || self.desktop.window(&s.bundle_id, &s.title).as_ref() != Ok(&s.window)
                || self.desktop.read(&s.window, el).as_ref() != Some(before)
                || self.desktop.foreground_excluding(&s.window).as_ref() != Ok(&focus)
                || stopped()
            {
                return false;
            }
            true
        };
        if !current(&expected_field) {
            return Err(STALE.into());
        }
        let changed = if expected_field.selection.is_none() {
            // Some single-line fields have no selection outside editing. Only
            // an explicit prefix/suffix edit is unambiguous for those fields.
            if expected_field.role == "AXTextArea" {
                return Err(UNSUPPORTED.into());
            }
            self.desktop
                .set_value(el, &expected)
                .map_err(|_| UNVERIFIED)?;
            true
        } else {
            // An explicit range also identifies the field to WebKit when
            // its reported insertion point is already at the requested end.
            let move_caret = expected_field.selection != Some(range)
                || expected_field.web_field && replacement.is_some();
            if move_caret {
                self.desktop
                    .set_selection(el, range)
                    .map_err(|_| UNVERIFIED)?;
                expected_field.selection = Some(range);
                // A failed or intercepted selection must never become a write.
                if !current(&expected_field) {
                    return Err(UNVERIFIED.into());
                }
            }
            if let Some(text) = replacement.filter(|t| !t.is_empty() || range.length != 0) {
                if stopped() {
                    return Err(UNVERIFIED.into());
                }
                if expected_field.web_field {
                    // This is selected before execution, never a retry of an
                    // uncertain AXSelectedText operation.
                    if !self.desktop.web_editor_ready(&s.window, el) || !current(&expected_field) {
                        return Err(UNVERIFIED.into());
                    }
                    self.desktop
                        .set_value(el, &expected)
                        .map_err(|_| UNVERIFIED)?;
                } else {
                    self.desktop
                        .replace_selection(el, text)
                        .map_err(|_| UNVERIFIED)?;
                }
                true
            } else {
                move_caret
            }
        };
        // The selected range can move after a replacement. Require exact text
        // and identity, and also exact selection for movement-only requests.
        let actual = self.desktop.read(&s.window, el).ok_or(UNVERIFIED)?;
        expected_field.value = expected;
        if replacement.is_some() {
            expected_field.selection = actual.selection;
        }
        if actual != expected_field
            || stopped()
            || self.desktop.window(&s.bundle_id, &s.title).as_ref() != Ok(&s.window)
            || self.desktop.foreground_excluding(&s.window).as_ref() != Ok(&focus)
        {
            return Err(UNVERIFIED.into());
        }
        Ok(match edit {
            Edit::Replace(_) => Outcome::SetValue {
                changed,
                verified: true,
            },
            Edit::Type { .. } => Outcome::Type {
                changed,
                verified: true,
            },
            Edit::Press(_) => Outcome::Press {
                changed,
                verified: true,
            },
        })
    }
}
