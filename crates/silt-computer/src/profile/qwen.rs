//! Qwen's `computer_use` function, as Qwen-Agent's cookbooks declare it
//! and Qwen2.5-VL, Qwen3-VL and UI-TARS-1.5 were trained to call: one
//! action per call, with a screenshot after every one, since the native
//! loop shows the model the screen each turn. Qwen3-VL speaks a 0–1000
//! grid; Qwen2.5-VL and UI-TARS pixels of the image they were shown.
//!
//! `screenshot` isn't in Qwen's list. It's added so a call can look
//! without acting, as input is refused until the model has looked.

use serde_json::json;

use super::{Args, CallError};
use crate::action::{Action, Button, Wait};
use crate::frame::{Frame, Grid};
use crate::key::Combo;
use crate::mcp::{Content, Tool, ToolResult};
use crate::run::{Done, Outcome, Seen};

pub(super) const TOOL: &str = "computer_use";

/// The most wheel notches one scroll may turn.
const MAX_NOTCHES: f64 = 50.0;

/// What `terminate` and `answer` get: they end the task in Qwen's loop,
/// which here is the model's own reply.
const FINISHED: &str = "Noted. Now say what you did and what you found, to finish.";

const ACTIONS: [&str; 15] = [
    "screenshot",
    "key",
    "type",
    "mouse_move",
    "left_click",
    "left_click_drag",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "scroll",
    "hscroll",
    "wait",
    "terminate",
    "answer",
];

pub(super) fn tools(grid: Grid) -> Vec<Tool> {
    let space = match grid {
        Grid::Pixels => "pixels of the latest screenshot, (0, 0) at its top left".to_owned(),
        Grid::Normalized(n) => format!(
            "a 0–{n} grid over the latest screenshot, whatever its size: (0, 0) at its top left, ({n}, {n}) at its bottom right"
        ),
    };
    let description = format!(
        "Use a mouse and keyboard to interact with a computer, and see its screen.\n\
* This is a desktop GUI. Start with `screenshot` to see it; every call answers with a screenshot taken after it.\n\
* Coordinates are in {space}.\n\
* Some applications take time to start or respond: `wait`, then look again.\n\
* Click elements in their centre, after finding them in the latest screenshot."
    );
    let actions = "The action to perform:\n\
* `screenshot`: look at the screen without acting.\n\
* `key`: press the keys in order, then release them in reverse, such as [\"ctrl\", \"s\"].\n\
* `type`: type a string of text.\n\
* `mouse_move`: move the cursor to `coordinate`.\n\
* `left_click`, `right_click`, `middle_click`, `double_click`, `triple_click`: click at `coordinate`, or where the cursor is.\n\
* `left_click_drag`: press the left button where the cursor is, drag to `coordinate` and release.\n\
* `scroll`: turn the wheel by `pixels` notches at `coordinate`, or where the cursor is; positive scrolls up.\n\
* `hscroll`: the same sideways; positive scrolls right.\n\
* `wait`: wait `time` seconds.\n\
* `terminate`: end the task, with `status`.\n\
* `answer`: give the answer to the task, in `text`.";
    vec![Tool::new(
        TOOL,
        &description,
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ACTIONS, "description": actions},
                "keys": {"type": "array", "items": {"type": "string"}, "description": "Required only by `action=key`."},
                "text": {"type": "string", "description": "Required only by `action=type` and `action=answer`."},
                "coordinate": {
                    "type": "array",
                    "items": {"type": "number"},
                    "minItems": 2,
                    "maxItems": 2,
                    "description": "(x, y): where to move the mouse to. Required by `action=mouse_move` and `action=left_click_drag`.",
                },
                "pixels": {"type": "number", "description": "How far to scroll. Required only by `action=scroll` and `action=hscroll`."},
                "time": {"type": "number", "description": "The seconds to wait. Required only by `action=wait`."},
                "status": {"type": "string", "enum": ["success", "failure"], "description": "Required only by `action=terminate`."},
            },
            "required": ["action"],
        }),
    )]
}

pub(super) fn parse(args: &Args<'_>, frame: &Frame) -> Result<Vec<Action>, CallError> {
    let at = || args.coordinate("coordinate", frame);
    let to = || at()?.ok_or_else(|| args.invalid("coordinate", "is required"));
    let click = |button, count| -> Result<Action, CallError> {
        Ok(Action::Click { at: at()?, button, count, modifiers: Combo::default() })
    };
    let notches = || -> Result<i32, CallError> {
        let n = args.require_number("pixels")?;
        #[expect(clippy::cast_possible_truncation, reason = "clamped to a sane range")]
        let n = n.round().clamp(-MAX_NOTCHES, MAX_NOTCHES) as i32;
        Ok(n)
    };
    let action = match args.string("action")? {
        "screenshot" => return Ok(vec![Action::Screenshot]),
        "terminate" | "answer" => return Ok(Vec::new()),
        "key" => {
            let names = args.strings("keys")?;
            Action::Key { combo: Combo::from_names(names).map_err(|e| args.invalid("keys", e))?, repeat: 1 }
        }
        "type" => Action::Type { text: args.string("text")?.to_owned() },
        "mouse_move" => Action::Move { to: to()?, modifiers: Combo::default() },
        "left_click" => click(Button::Left, 1)?,
        "right_click" => click(Button::Right, 1)?,
        "middle_click" => click(Button::Middle, 1)?,
        "double_click" => click(Button::Left, 2)?,
        "triple_click" => click(Button::Left, 3)?,
        "left_click_drag" => {
            let end = to()?;
            return Ok(vec![
                Action::MouseDown { at: None, button: Button::Left },
                Action::Move { to: end, modifiers: Combo::default() },
                Action::MouseUp { at: None, button: Button::Left },
                Action::Screenshot,
            ]);
        }
        "scroll" => Action::Scroll { at: at()?, dx: 0, dy: -notches()?, modifiers: Combo::default() },
        "hscroll" => Action::Scroll { at: at()?, dx: notches()?, dy: 0, modifiers: Combo::default() },
        "wait" => Action::Wait(Wait::For(args.seconds("time", Some(1.0))?)),
        other => return Err(args.invalid("action", format!("{other:?} isn't an action"))),
    };
    Ok(vec![action, Action::Screenshot])
}

pub(super) fn answer(outcome: &Outcome) -> ToolResult {
    if outcome.done.is_empty() {
        return ToolResult::ok(vec![Content::text(FINISHED)]);
    }
    let mut content = Vec::new();
    let error = outcome.first_error().and_then(|(_, done)| match done {
        Done::Failed(f) => Some(format!("Error: {}", f.message)),
        Done::Refused(halt) => Some(format!("Not done: {}", halt.message())),
        Done::Ran | Done::Seen(_) => None,
    });
    match &error {
        Some(error) => content.push(Content::text(error)),
        None if outcome.done.iter().all(|d| matches!(d, Done::Seen(_))) => {}
        None => content.push(Content::text("Done.")),
    }
    if let Some(hint) = outcome.hint {
        content.push(Content::text(hint.message()));
    }
    if let Some(Done::Seen(Seen::Image(shot))) = outcome.done.last() {
        content.push(Content::png(shot));
    }
    ToolResult { content, is_error: error.is_some() }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn every_action_is_described() {
        let listed = serde_json::to_value(tools(Grid::Normalized(1000))).unwrap();
        let described = listed[0]["inputSchema"]["properties"]["action"]["description"].as_str().unwrap().to_owned();
        for action in ACTIONS {
            assert!(described.contains(&format!("`{action}`")), "{action} isn't described");
        }
        let text = |value: &Value| value[0]["description"].as_str().unwrap().to_owned();
        assert!(text(&listed).contains("0–1000 grid"));
        assert!(text(&serde_json::to_value(tools(Grid::Pixels)).unwrap()).contains("pixels of the latest screenshot"));
    }
}
