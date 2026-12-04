//! Google's Interactions API `computer_use`: one function call an action,
//! each with the model's `intent`, on a grid normalized to 1000, answered
//! with a JSON result and a screenshot.

use serde_json::{Value, json};

use super::{Args, CallError, Target, notches};
use crate::action::{Action, Button, Wait};
use crate::frame::Frame;
use crate::key::{Combo, Key};
use crate::mcp::{Content, Tool, ToolResult};
use crate::run::{Done, Outcome, Seen};

/// Where `magnitude_in_pixels` is left out.
const SCROLL: f64 = 300.0;

const BROWSER_ONLY: [&str; 3] = ["navigate", "go_back", "go_forward"];

pub(super) fn tools(target: Target) -> Vec<Tool> {
    let coord = json!({"type": "integer", "minimum": 0, "maximum": 999});
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        let mut properties = properties;
        properties["intent"] = json!({"type": "string", "description": "Why you take this action, in one line."});
        let mut required = required.to_vec();
        required.push("intent");
        Tool::new(
            name,
            description,
            json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false}),
        )
    };
    let at = || json!({"x": coord, "y": coord});
    let key = json!({"key": {"type": "string", "description": "A key, such as Enter, Control or a."}});
    let mut tools = vec![
        tool("click", "Click at x, y on the 0-999 grid.", at(), &["x", "y"]),
        tool("double_click", "Double-click at x, y.", at(), &["x", "y"]),
        tool("triple_click", "Triple-click at x, y.", at(), &["x", "y"]),
        tool("middle_click", "Middle-click at x, y.", at(), &["x", "y"]),
        tool("right_click", "Right-click at x, y.", at(), &["x", "y"]),
        tool("move", "Move the pointer to x, y.", at(), &["x", "y"]),
        tool("mouse_down", "Press the left button at x, y.", at(), &["x", "y"]),
        tool("mouse_up", "Release the left button at x, y.", at(), &["x", "y"]),
        tool(
            "type",
            "Type text where the focus is.",
            json!({
                "text": {"type": "string"},
                "press_enter": {"type": "boolean", "default": false},
            }),
            &["text"],
        ),
        tool(
            "drag_and_drop",
            "Drag from start_x, start_y to end_x, end_y.",
            json!({"start_x": coord, "start_y": coord, "end_x": coord, "end_y": coord}),
            &["start_x", "start_y", "end_x", "end_y"],
        ),
        tool(
            "wait",
            "Wait a number of seconds.",
            json!({"seconds": {"type": "integer", "minimum": 0, "maximum": 300, "default": 1}}),
            &[],
        ),
        tool("press_key", "Press and release a key.", key.clone(), &["key"]),
        tool("key_down", "Press a key and keep it down.", key.clone(), &["key"]),
        tool("key_up", "Release a key.", key, &["key"]),
        tool(
            "hotkey",
            "Press keys together, such as [\"Control\", \"c\"].",
            json!({"keys": {"type": "array", "items": {"type": "string"}, "minItems": 1}}),
            &["keys"],
        ),
        tool("take_screenshot", "Take a screenshot.", json!({}), &[]),
        tool(
            "scroll",
            "Scroll at x, y.",
            json!({
                "x": coord,
                "y": coord,
                "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                "magnitude_in_pixels": {"type": "integer", "minimum": 0, "maximum": 999, "default": 300},
            }),
            &["x", "y", "direction"],
        ),
    ];
    if target == Target::Browser {
        tools.extend([
            tool("navigate", "Open a URL in the browser.", json!({"url": {"type": "string"}}), &["url"]),
            tool("go_back", "Go back in the browser.", json!({}), &[]),
            tool("go_forward", "Go forward in the browser.", json!({}), &[]),
        ]);
    }
    tools
}

pub(super) fn parse(
    tool: &str,
    args: &Args<'_>,
    frame: &Frame,
    target: Target,
) -> Result<(Vec<Action>, Option<String>), CallError> {
    if target == Target::Desktop && BROWSER_ONLY.contains(&tool) {
        return Err(CallError::UnknownTool(tool.to_owned()));
    }
    let at = || args.xy("x", "y", frame);
    let click = |button, count| -> Result<Action, CallError> {
        Ok(Action::Click { at: Some(at()?), button, count, modifiers: Combo::default() })
    };
    let key = || -> Result<Key, CallError> { args.string("key")?.trim().parse().map_err(|e| args.invalid("key", e)) };
    let tap = |keys: Vec<Key>| Action::Key { combo: Combo(keys), repeat: 1 };
    let mut actions = match tool {
        "click" => vec![click(Button::Left, 1)?],
        "double_click" => vec![click(Button::Left, 2)?],
        "triple_click" => vec![click(Button::Left, 3)?],
        "middle_click" => vec![click(Button::Middle, 1)?],
        "right_click" => vec![click(Button::Right, 1)?],
        "move" => vec![Action::Move { to: at()?, modifiers: Combo::default() }],
        "mouse_down" => vec![Action::MouseDown { at: Some(at()?), button: Button::Left }],
        "mouse_up" => vec![Action::MouseUp { at: Some(at()?), button: Button::Left }],
        "type" => {
            let mut actions = vec![Action::Type { text: args.string("text")?.to_owned() }];
            if args.bool("press_enter")? {
                actions.push(tap(vec![Key::Enter]));
            }
            actions
        }
        "drag_and_drop" => vec![Action::Drag {
            path: vec![args.xy("start_x", "start_y", frame)?, args.xy("end_x", "end_y", frame)?],
            button: Button::Left,
            modifiers: Combo::default(),
        }],
        "wait" => vec![Action::Wait(Wait::For(args.seconds("seconds", Some(1.0))?))],
        "press_key" => {
            vec![Action::Key { combo: Combo::parse(args.string("key")?).map_err(|e| args.invalid("key", e))?, repeat: 1 }]
        }
        "key_down" => vec![Action::KeyDown { key: key()? }],
        "key_up" => vec![Action::KeyUp { key: key()? }],
        "hotkey" => {
            let mut keys = Vec::new();
            for name in args.strings("keys")? {
                keys.extend(Combo::parse(name).map_err(|e| args.invalid("keys", e))?.0);
            }
            vec![tap(keys)]
        }
        "take_screenshot" => vec![],
        "scroll" => {
            let n = notches(args.number("magnitude_in_pixels")?.unwrap_or(SCROLL).abs());
            let (dx, dy) = match args.string("direction")? {
                "up" => (0, -n),
                "down" => (0, n),
                "left" => (-n, 0),
                "right" => (n, 0),
                other => {
                    return Err(args.invalid("direction", format!("{other:?} isn't up, down, left or right")));
                }
            };
            vec![Action::Scroll { at: Some(at()?), dx, dy, modifiers: Combo::default() }]
        }
        "navigate" => vec![
            tap(vec![Key::Ctrl, Key::Char('l')]),
            Action::Type { text: args.string("url")?.to_owned() },
            tap(vec![Key::Enter]),
        ],
        "go_back" => vec![tap(vec![Key::Alt, Key::Left])],
        "go_forward" => vec![tap(vec![Key::Alt, Key::Right])],
        _ => return Err(CallError::UnknownTool(tool.to_owned())),
    };
    // Every native answer carries the screen after the action.
    actions.push(Action::Screenshot);
    Ok((actions, args.str("intent")?.map(str::to_owned)))
}

pub(super) fn answer(outcome: &Outcome) -> ToolResult {
    let error = outcome.first_error().map(|(_, done)| match done {
        Done::Failed(f) => f.message.clone(),
        Done::Refused(halt) => halt.message().to_owned(),
        Done::Ran | Done::Seen(_) => String::new(),
    });
    let mut result = serde_json::Map::new();
    if let Some(error) = &error {
        result.insert("error".to_owned(), json!(error));
    }
    if let Some(hint) = outcome.hint {
        result.insert("hint".to_owned(), json!(hint.message()));
    }
    let mut content = vec![Content::text(Value::Object(result).to_string())];
    if let Some(Done::Seen(Seen::Image(shot))) = outcome.done.last() {
        content.push(Content::png(shot));
    }
    ToolResult { content, is_error: error.is_some() }
}

pub(super) fn invalid(error: &CallError) -> ToolResult {
    ToolResult::error(json!({"error": error.to_string()}).to_string())
}
