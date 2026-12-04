//! Anthropic's `computer_toolset_20260801`: 17 member tools, each call one
//! action, in pixels of the full screenshot.

use serde_json::{Value, json};

use super::{Args, CallError};
use crate::action::{Action, Button, Wait};
use crate::frame::{Frame, View};
use crate::key::Combo;
use crate::mcp::{Content, Tool, ToolResult};
use crate::run::{Done, Outcome, Seen};

/// The toolset's exact text for every call after a failure.
pub const HALT: &str = "Not executed: an earlier computer action in this turn failed.";

fn coordinate(what: &str) -> Value {
    json!({
        "type": "array",
        "items": {"type": "integer", "minimum": 0},
        "minItems": 2,
        "maxItems": 2,
        "description": what,
    })
}

fn modifiers() -> Value {
    json!({
        "type": "string",
        "description": "Modifier keys to hold during the action: shift, ctrl, alt, super, or a +-joined combination such as ctrl+shift.",
    })
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn click(name: &str, what: &str) -> Tool {
    Tool::new(
        name,
        &format!("{what} at a coordinate in screenshot pixels, or where the cursor is."),
        object(
            json!({
                "coordinate": coordinate("[x, y] in screenshot pixels, from the top left."),
                "text": modifiers(),
            }),
            &[],
        ),
    )
}

pub(super) fn tools() -> Vec<Tool> {
    let duration = |what: &str| json!({"type": "number", "minimum": 0, "maximum": 300, "description": what});
    vec![
        Tool::new("screenshot", "Capture the full display and return it as an image.", object(json!({}), &[])),
        Tool::new(
            "zoom",
            "Return a region of the screen at full resolution, to read small text. Coordinates stay in full-screenshot pixels.",
            object(
                json!({"region": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0},
                    "minItems": 4,
                    "maxItems": 4,
                    "description": "[x0, y0, x1, y1]: the top-left and bottom-right corners of the area to inspect.",
                }}),
                &["region"],
            ),
        ),
        click("left_click", "Click the left mouse button"),
        click("right_click", "Click the right mouse button"),
        click("middle_click", "Click the middle mouse button"),
        click("double_click", "Double-click the left mouse button"),
        click("triple_click", "Triple-click the left mouse button"),
        Tool::new(
            "left_click_drag",
            "Press the left button at start_coordinate, drag to coordinate, and release.",
            object(
                json!({
                    "start_coordinate": coordinate("[x, y] where the drag starts."),
                    "coordinate": coordinate("[x, y] where the drag ends."),
                    "text": modifiers(),
                }),
                &["start_coordinate", "coordinate"],
            ),
        ),
        Tool::new(
            "mouse_move",
            "Move the cursor to a coordinate.",
            object(json!({"coordinate": coordinate("[x, y] in screenshot pixels.")}), &["coordinate"]),
        ),
        Tool::new(
            "left_mouse_down",
            "Press the left mouse button where the cursor is. Move the cursor with mouse_move first.",
            object(json!({}), &[]),
        ),
        Tool::new(
            "left_mouse_up",
            "Release the left mouse button where the cursor is. Move the cursor with mouse_move first.",
            object(json!({}), &[]),
        ),
        Tool::new("cursor_position", "Return the cursor's position in screenshot pixels.", object(json!({}), &[])),
        Tool::new(
            "scroll",
            "Scroll by scroll-wheel clicks, at a coordinate or where the cursor is.",
            object(
                json!({
                    "scroll_direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                    "scroll_amount": {"type": "integer", "minimum": 0, "maximum": 100, "description": "The number of scroll-wheel clicks."},
                    "coordinate": coordinate("[x, y] to scroll at."),
                    "text": modifiers(),
                }),
                &["scroll_direction", "scroll_amount"],
            ),
        ),
        Tool::new(
            "type",
            "Type a string of text.",
            object(json!({"text": {"type": "string", "description": "The string to type."}}), &["text"]),
        ),
        Tool::new(
            "key",
            "Press a key or a combination.",
            object(
                json!({
                    "text": {"type": "string", "description": "A key or a +-joined combination such as \"Return\", \"ctrl+s\" or \"alt+Tab\"."},
                    "repeat": {"type": "integer", "minimum": 1, "maximum": 100, "default": 1},
                }),
                &["text"],
            ),
        ),
        Tool::new(
            "hold_key",
            "Hold a key or a combination down for a duration.",
            object(
                json!({
                    "text": {"type": "string", "description": "A key or a +-joined combination."},
                    "duration": duration("Seconds, up to 300."),
                }),
                &["text", "duration"],
            ),
        ),
        Tool::new("wait", "Wait for a duration.", object(json!({"duration": duration("Seconds, up to 300.")}), &["duration"])),
    ]
}

pub(super) fn parse(tool: &str, args: &Args<'_>, frame: &Frame) -> Result<Vec<Action>, CallError> {
    let mods = || -> Result<Combo, CallError> {
        args.str("text")?
            .map(|t| Combo::modifiers(t).map_err(|e| args.invalid("text", e)))
            .transpose()
            .map(Option::unwrap_or_default)
    };
    let click = |button, count| -> Result<Action, CallError> {
        Ok(Action::Click { at: args.coordinate("coordinate", frame)?, button, count, modifiers: mods()? })
    };
    let required = |key: &str| args.coordinate(key, frame)?.ok_or_else(|| args.invalid(key, "is required"));
    let combo = || Combo::parse(args.string("text")?).map_err(|e| args.invalid("text", e));
    let action = match tool {
        "screenshot" => Action::Screenshot,
        "zoom" => {
            let region = args.numbers::<4>("region")?.ok_or_else(|| args.invalid("region", "is required"))?;
            Action::Zoom { region: frame.region_to_canvas(region, View::Full).map_err(|e| args.invalid("region", e))? }
        }
        "left_click" => click(Button::Left, 1)?,
        "right_click" => click(Button::Right, 1)?,
        "middle_click" => click(Button::Middle, 1)?,
        "double_click" => click(Button::Left, 2)?,
        "triple_click" => click(Button::Left, 3)?,
        "left_click_drag" => Action::Drag {
            path: vec![required("start_coordinate")?, required("coordinate")?],
            button: Button::Left,
            modifiers: mods()?,
        },
        "mouse_move" => Action::Move { to: required("coordinate")?, modifiers: Combo::default() },
        "left_mouse_down" => Action::MouseDown { at: None, button: Button::Left },
        "left_mouse_up" => Action::MouseUp { at: None, button: Button::Left },
        "cursor_position" => Action::CursorPosition,
        "scroll" => {
            let amount = i32::try_from(args.int("scroll_amount", 0..=100, None)?).unwrap_or(0);
            let (dx, dy) = match args.string("scroll_direction")? {
                "up" => (0, -amount),
                "down" => (0, amount),
                "left" => (-amount, 0),
                "right" => (amount, 0),
                other => {
                    return Err(args.invalid("scroll_direction", format!("{other:?} isn't up, down, left or right")));
                }
            };
            Action::Scroll { at: args.coordinate("coordinate", frame)?, dx, dy, modifiers: mods()? }
        }
        "type" => Action::Type { text: args.string("text")?.to_owned() },
        "key" => Action::Key { combo: combo()?, repeat: u16::try_from(args.int("repeat", 1..=100, Some(1))?).unwrap_or(1) },
        "hold_key" => Action::HoldKey { combo: combo()?, duration: args.seconds("duration", None)? },
        "wait" => Action::Wait(Wait::For(args.seconds("duration", None)?)),
        _ => return Err(CallError::UnknownTool(tool.to_owned())),
    };
    Ok(vec![action])
}

pub(super) fn answer(outcome: &Outcome, frame: &Frame) -> ToolResult {
    let Some(done) = outcome.done.first() else {
        return ToolResult::ok(vec![Content::text("OK")]);
    };
    let mut result = match done {
        Done::Refused(_) => return ToolResult::error(HALT),
        Done::Failed(f) => return ToolResult::error(format!("Error: {}", f.message)),
        Done::Ran => ToolResult::ok(vec![Content::text("OK")]),
        Done::Seen(Seen::Image(shot)) => ToolResult::ok(vec![Content::png(shot)]),
        Done::Seen(Seen::Cursor(p)) => {
            let (x, y) = frame.from_canvas(*p, View::Full).unwrap_or((p.x, p.y));
            ToolResult::ok(vec![Content::text(format!("X={x}, Y={y}"))])
        }
        Done::Seen(Seen::Ax(text)) => ToolResult::ok(vec![Content::text(text.clone())]),
    };
    if let Some(hint) = outcome.hint {
        result.content.push(Content::text(hint.message()));
    }
    result
}
