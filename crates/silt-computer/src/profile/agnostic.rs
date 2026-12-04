//! The format for models without one, after microsoft/Hybrid-Computer-Use:
//! a `gui` tool batching up to 64 actions with waits inside the call, and
//! one envelope for every answer.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use super::{Args, CallError, MAX_BATCH, notches};
use crate::action::{Action, Button, Wait};
use crate::frame::{Frame, View};
use crate::key::Combo;
use crate::mcp::{Content, Tool, ToolResult};
use crate::rules::Halt;
use crate::run::{Done, Outcome, Seen, button};

pub(super) const TOOL: &str = "gui";

/// A plain `wait`.
const WAIT: Duration = Duration::from_secs(1);
/// The most one call may wait in all.
const MAX_WAIT: Duration = Duration::from_secs(20);

pub(super) fn tools() -> Vec<Tool> {
    let num = json!({"type": "number"});
    let keys = json!({
        "type": "array",
        "items": {"type": "string", "enum": ["CTRL", "SHIFT", "ALT", "SUPER"]},
        "maxItems": 4,
        "description": "Modifiers held during the action.",
    });
    let action = |kind: &str, properties: Value, required: &[&str]| {
        let mut properties = properties;
        properties["type"] = json!({"const": kind});
        let mut required = required.to_vec();
        required.insert(0, "type");
        json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
    };
    let point = json!({
        "type": "object",
        "properties": {"x": num, "y": num},
        "required": ["x", "y"],
        "additionalProperties": false,
    });
    let actions = json!([
        action(
            "click",
            json!({
                "x": num, "y": num,
                "button": {"type": "string", "enum": ["left", "right", "wheel", "back", "forward"], "default": "left"},
                "keys": keys,
            }),
            &["x", "y"]
        ),
        action("double_click", json!({"x": num, "y": num, "keys": keys}), &["x", "y"]),
        action("move", json!({"x": num, "y": num, "keys": keys}), &["x", "y"]),
        action(
            "drag",
            json!({"path": {"type": "array", "items": point, "minItems": 2, "maxItems": 256}, "keys": keys}),
            &["path"]
        ),
        action(
            "scroll",
            json!({
                "x": num, "y": num,
                "scroll_x": {"type": "number", "minimum": -2000, "maximum": 2000, "description": "Pixels right; negative is left."},
                "scroll_y": {"type": "number", "minimum": -2000, "maximum": 2000, "description": "Pixels down; negative is up."},
                "keys": keys,
            }),
            &["x", "y"]
        ),
        action("type", json!({"text": {"type": "string", "maxLength": 10000}}), &["text"]),
        action(
            "keypress",
            json!({
                "keys": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 8, "description": "One chord, such as [\"CTRL\", \"S\"]."},
            }),
            &["keys"]
        ),
        action(
            "wait",
            json!({
                "until": {"type": "string", "enum": ["settled"], "description": "Wait until the screen stops changing, rather than one second."},
                "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 20000, "default": 5000},
            }),
            &[]
        ),
        action("screenshot", json!({}), &[]),
        action(
            "zoom",
            json!({
                "region": {"type": "array", "items": num, "minItems": 4, "maxItems": 4, "description": "[x0, y0, x1, y1] in screenshot pixels."},
            }),
            &["region"]
        ),
    ]);
    vec![Tool::new(
        TOOL,
        "Drive the screen by pixels: up to 64 actions run in order, settling after each, with waits inside the call. Every answer starts with a JSON status line {ok, code, hint, completed, windows}, then the screenshot when the batch ends with one. Input is refused until you have looked at the screen, and again after a failure or a change you haven't seen.",
        json!({
            "type": "object",
            "properties": {
                "actions": {"type": "array", "items": {"anyOf": actions}, "minItems": 1, "maxItems": MAX_BATCH},
            },
            "required": ["actions"],
            "additionalProperties": false,
        }),
    )]
}

pub(super) fn parse(args: &Args<'_>, frame: &Frame) -> Result<Vec<Action>, CallError> {
    let actions = args.items("actions", MAX_BATCH)?.iter().map(|a| action(a, frame)).collect::<Result<Vec<_>, _>>()?;
    let waited: Duration = actions
        .iter()
        .map(|a| match a {
            Action::Wait(Wait::For(d) | Wait::Settled(d)) => *d,
            _ => Duration::ZERO,
        })
        .sum();
    if waited > MAX_WAIT {
        return Err(args.invalid("actions", format!("waits add up to more than {} s", MAX_WAIT.as_secs())));
    }
    Ok(actions)
}

fn action(a: &Args<'_>, frame: &Frame) -> Result<Action, CallError> {
    let keys = || -> Result<Combo, CallError> {
        if a.get("keys").is_none() {
            return Ok(Combo::default());
        }
        let combo = Combo::from_names(a.strings("keys")?).map_err(|e| a.invalid("keys", e))?;
        if combo.0.iter().all(|k| k.is_modifier()) {
            Ok(combo)
        } else {
            Err(a.invalid("keys", "holds only CTRL, SHIFT, ALT and SUPER"))
        }
    };
    let at = || a.xy("x", "y", frame);
    Ok(match a.string("type")? {
        "click" => Action::Click {
            at: Some(at()?),
            button: match a.str("button")? {
                None => Button::Left,
                Some(b) => button(b).ok_or_else(|| a.invalid("button", format!("{b:?} isn't a button")))?,
            },
            count: 1,
            modifiers: keys()?,
        },
        "double_click" => Action::Click { at: Some(at()?), button: Button::Left, count: 2, modifiers: keys()? },
        "move" => Action::Move { to: at()?, modifiers: keys()? },
        "drag" => {
            let points = a.items("path", 256)?;
            if points.len() < 2 {
                return Err(a.invalid("path", "must hold at least 2 points"));
            }
            Action::Drag {
                path: points.iter().map(|p| p.xy("x", "y", frame)).collect::<Result<_, _>>()?,
                button: Button::Left,
                modifiers: keys()?,
            }
        }
        "scroll" => {
            let (dx, dy) = (a.number("scroll_x")?.unwrap_or(0.0), a.number("scroll_y")?.unwrap_or(0.0));
            if dx == 0.0 && dy == 0.0 {
                return Err(a.invalid("scroll_y", "scroll_x or scroll_y must not be 0"));
            }
            Action::Scroll { at: Some(at()?), dx: notches(dx), dy: notches(dy), modifiers: keys()? }
        }
        "type" => Action::Type { text: a.string("text")?.to_owned() },
        "keypress" => Action::Key { combo: Combo::from_names(a.strings("keys")?).map_err(|e| a.invalid("keys", e))?, repeat: 1 },
        "wait" => match a.str("until")? {
            None => Action::Wait(Wait::For(WAIT)),
            Some("settled") => {
                let ms = a.int("timeout_ms", 1..=20_000, Some(5000))?;
                Action::Wait(Wait::Settled(Duration::from_millis(ms.unsigned_abs())))
            }
            Some(other) => return Err(a.invalid("until", format!("{other:?} isn't settled"))),
        },
        "screenshot" => Action::Screenshot,
        "zoom" => {
            let region = a.numbers::<4>("region")?.ok_or_else(|| a.invalid("region", "is required"))?;
            Action::Zoom { region: frame.region_to_canvas(region, View::Full).map_err(|e| a.invalid("region", e))? }
        }
        other => return Err(a.invalid("type", format!("{other:?} isn't an action"))),
    })
}

/// The status line every answer starts with.
#[derive(Debug, Serialize)]
struct Envelope<'a> {
    ok: bool,
    code: Option<&'a str>,
    /// The argument that was wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    hint: Option<String>,
    completed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows: Option<Vec<WindowLine<'a>>>,
}

#[derive(Debug, Serialize)]
struct WindowLine<'a> {
    #[serde(rename = "ref")]
    r: String,
    title: &'a str,
    app: &'a str,
    focused: bool,
}

const fn halt_code(halt: Halt) -> &'static str {
    match halt {
        Halt::Unseen | Halt::Changed => "frame_stale",
        Halt::Failed => "halted",
    }
}

pub(super) fn answer(outcome: &Outcome) -> ToolResult {
    let error = outcome.first_error();
    let (code, why) = match error {
        Some((i, Done::Failed(f))) => (Some(f.code.as_str()), Some(format!("action {} failed: {}", i + 1, f.message))),
        Some((i, Done::Refused(halt))) => (Some(halt_code(*halt)), Some(format!("action {}: {}", i + 1, halt.message()))),
        _ => (None, None),
    };
    let hint = match (why, outcome.hint) {
        (Some(why), _) => Some(why),
        (None, Some(hint)) => Some(hint.message().to_owned()),
        (None, None) => None,
    };
    let envelope = Envelope {
        ok: error.is_none(),
        code,
        path: None,
        hint,
        completed: outcome.completed(),
        windows: outcome.windows.as_ref().map(|ws| {
            ws.iter()
                .enumerate()
                .map(|(i, w)| WindowLine { r: format!("w{}", i + 1), title: &w.title, app: &w.app, focused: w.focused })
                .collect()
        }),
    };
    let mut content = vec![Content::text(serde_json::to_string(&envelope).unwrap_or_default())];
    // Every snapshot and diff, as each act's diff is news; only the last
    // image, as an earlier one is already out of date.
    content.extend(outcome.done.iter().filter_map(|d| match d {
        Done::Seen(Seen::Ax(text)) => Some(Content::text(text.clone())),
        _ => None,
    }));
    if let Some(Done::Seen(Seen::Image(shot))) = outcome.done.last() {
        content.push(Content::png(shot));
    }
    ToolResult { content, is_error: error.is_some() }
}

pub(super) fn invalid(error: &CallError) -> ToolResult {
    let envelope = Envelope {
        ok: false,
        code: Some("invalid_argument"),
        path: match error {
            CallError::UnknownTool(_) => None,
            CallError::Invalid { path, .. } => Some(path),
        },
        hint: Some(error.to_string()),
        completed: 0,
        windows: None,
    };
    ToolResult::error(serde_json::to_string(&envelope).unwrap_or_default())
}
