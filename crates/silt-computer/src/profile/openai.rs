//! OpenAI's `{"type": "computer"}`: one call carries a batch of actions,
//! run in order and answered with one screenshot taken after them.

use std::time::Duration;

use serde_json::{Value, json};

use super::{Args, CallError, MAX_BATCH, notches};
use crate::action::{Action, Button, Wait};
use crate::frame::Frame;
use crate::key::Combo;
use crate::mcp::{Content, Tool, ToolResult};
use crate::run::{Done, Outcome, Seen, button};

pub(super) const TOOL: &str = "computer";

/// `wait` has no duration; the reference clients wait two seconds.
const WAIT: Duration = Duration::from_secs(2);

pub(super) fn tools() -> Vec<Tool> {
    let int = json!({"type": "integer"});
    let keys = json!({
        "type": "array",
        "items": {"type": "string"},
        "description": "Modifier keys held during the action, such as [\"SHIFT\"].",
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
        "properties": {"x": int, "y": int},
        "required": ["x", "y"],
        "additionalProperties": false,
    });
    let actions = json!([
        action(
            "click",
            json!({
                "button": {"type": "string", "enum": ["left", "right", "wheel", "back", "forward"]},
                "x": int, "y": int, "keys": keys,
            }),
            &["button", "x", "y"]
        ),
        action("double_click", json!({"x": int, "y": int, "keys": keys}), &["x", "y"]),
        action(
            "drag",
            json!({
                "path": {"type": "array", "items": point, "minItems": 2},
                "keys": keys,
            }),
            &["path"]
        ),
        action("move", json!({"x": int, "y": int, "keys": keys}), &["x", "y"]),
        action(
            "scroll",
            json!({
                "x": int, "y": int,
                "scroll_x": {"type": "integer", "description": "Pixels to scroll right; negative scrolls left."},
                "scroll_y": {"type": "integer", "description": "Pixels to scroll down; negative scrolls up."},
                "keys": keys,
            }),
            &["x", "y", "scroll_x", "scroll_y"]
        ),
        action(
            "keypress",
            json!({
                "keys": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "Keys pressed together, such as [\"CTRL\", \"S\"]."},
            }),
            &["keys"]
        ),
        action("type", json!({"text": {"type": "string"}}), &["text"]),
        action("wait", json!({}), &[]),
        action("screenshot", json!({}), &[]),
    ]);
    vec![Tool::new(
        TOOL,
        "Use the computer: run a batch of actions in order, in screenshot pixels, and get a screenshot taken after them. The first call may contain only a screenshot action.",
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
    let mut actions = args.items("actions", MAX_BATCH)?.iter().map(|a| action(a, frame)).collect::<Result<Vec<_>, _>>()?;
    if actions.last() != Some(&Action::Screenshot) {
        actions.push(Action::Screenshot);
    }
    Ok(actions)
}

fn action(a: &Args<'_>, frame: &Frame) -> Result<Action, CallError> {
    let keys = || -> Result<Combo, CallError> {
        if a.get("keys").is_none() {
            return Ok(Combo::default());
        }
        Combo::from_names(a.strings("keys")?).map_err(|e| a.invalid("keys", e))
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
        "drag" => {
            let path = a.array("path")?;
            if path.len() < 2 {
                return Err(a.invalid("path", "must hold at least 2 points"));
            }
            let path = path
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let key = format!("path[{i}]");
                    match p {
                        Value::Array(_) => {
                            let pair = json!({"p": p});
                            let args = Args::nested(&pair, a.path(&key))?;
                            args.coordinate("p", frame)?.ok_or_else(|| a.invalid(&key, "is required"))
                        }
                        _ => Args::nested(p, a.path(&key))?.xy("x", "y", frame),
                    }
                })
                .collect::<Result<_, _>>()?;
            Action::Drag { path, button: Button::Left, modifiers: keys()? }
        }
        "move" => Action::Move { to: at()?, modifiers: keys()? },
        "scroll" => Action::Scroll {
            at: Some(at()?),
            dx: notches(a.number("scroll_x")?.unwrap_or(0.0)),
            dy: notches(a.number("scroll_y")?.unwrap_or(0.0)),
            modifiers: keys()?,
        },
        "keypress" => Action::Key { combo: Combo::from_names(a.strings("keys")?).map_err(|e| a.invalid("keys", e))?, repeat: 1 },
        "type" => Action::Type { text: a.string("text")?.to_owned() },
        "wait" => Action::Wait(Wait::For(WAIT)),
        "screenshot" => Action::Screenshot,
        other => return Err(a.invalid("type", format!("{other:?} isn't an action"))),
    })
}

pub(super) fn answer(outcome: &Outcome) -> ToolResult {
    let mut content = Vec::new();
    let error = outcome.first_error().map(|(i, done)| {
        let why = match done {
            Done::Failed(f) => f.message.clone(),
            Done::Refused(halt) => halt.message().to_owned(),
            Done::Ran | Done::Seen(_) => String::new(),
        };
        format!("Error: action {} of {} failed: {why} {} actions ran.", i + 1, outcome.done.len(), outcome.completed(),)
    });
    if let Some(error) = &error {
        content.push(Content::text(error));
    }
    if let Some(hint) = outcome.hint {
        content.push(Content::text(hint.message()));
    }
    if let Some(Done::Seen(Seen::Image(shot))) = outcome.done.last() {
        content.push(Content::png(shot));
    }
    ToolResult { content, is_error: error.is_some() }
}
