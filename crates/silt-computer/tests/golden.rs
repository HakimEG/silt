//! Each profile against its provider's documented examples: the tools it
//! lists, what each call parses into and the answer it gets, kept in
//! `tests/golden/`. `UPDATE_GOLDEN=1` writes them anew.

use std::path::PathBuf;

use serde_json::{Value, json};
use silt_computer::fake::FakeComputer;
use silt_computer::{Action, Computer, DEFAULT_CANVAS, Profile, Session, Target};

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)
}

/// `value` with every object's keys sorted, so the files read the same
/// whether or not serde_json keeps insertion order, which a workspace
/// build can turn on through another crate.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&map[k]))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

fn check(name: &str, actual: &Value) {
    let path = path(name);
    let text = serde_json::to_string_pretty(&sorted(actual)).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, text).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}; run with UPDATE_GOLDEN=1", path.display()));
    pretty_assertions::assert_eq!(expected, text, "{name} is out of date; run with UPDATE_GOLDEN=1");
}

/// Images as their size, not their bytes.
fn redact(mut answer: Value) -> Value {
    if let Some(content) = answer["content"].as_array_mut() {
        for block in content {
            if block["type"] == "image" {
                block["data"] = json!(png_size(block["data"].as_str().unwrap_or_default()));
            }
        }
    }
    answer
}

/// `<png WxH>`, from the PNG's header.
fn png_size(data: &str) -> String {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert_eq!(&bytes[1..4], b"PNG");
    let be = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    format!("<png {}x{}>", be(16), be(20))
}

/// Runs each case's call on a fresh desktop the model has looked at once.
fn calls(profile: Profile, display: (u32, u32), target: Target, cases: &Value) -> Value {
    let cases = cases.as_array().unwrap();
    let mut out = Vec::new();
    for case in cases {
        let mut desktop = FakeComputer::new(display.0, display.1, 1.0);
        let mut session = Session::new(desktop.display(), DEFAULT_CANVAS, profile.grid());
        session.run(&mut desktop, &[Action::Screenshot], false);
        let tool = case["tool"].as_str().unwrap();
        let args = &case["arguments"];
        let mut result = json!({
            "source": case["source"],
            "tool": tool,
            "arguments": args,
        });
        match profile.parse(tool, args, session.frame(), target) {
            Ok(call) => {
                result["actions"] = serde_json::to_value(&call.actions).unwrap();
                if let Some(intent) = &call.intent {
                    result["intent"] = json!(intent);
                }
                let outcome = session.run(&mut desktop, &call.actions, profile.lists_windows(tool));
                result["inputs"] = serde_json::to_value(&desktop.inputs).unwrap();
                result["answer"] = redact(serde_json::to_value(profile.answer(&call, &outcome, session.frame())).unwrap());
            }
            Err(e) => {
                result["answer"] = redact(serde_json::to_value(profile.invalid(tool, &e)).unwrap());
            }
        }
        out.push(result);
    }
    Value::Array(out)
}

fn tools(profile: Profile, target: Target) -> Value {
    serde_json::to_value(profile.tools(target)).unwrap()
}

fn case(source: &str, tool: &str, arguments: Value) -> Value {
    json!({"source": source, "tool": tool, "arguments": arguments})
}

const CLAUDE_DOCS: &str = "platform.claude.com computer use tool";
const OPENAI_DOCS: &str = "developers.openai.com computer use";
const GEMINI_DOCS: &str = "aistudio.google.com computer use";
const HYBRID_DOCS: &str = "microsoft/Hybrid-Computer-Use";
const SILT: &str = "silt";

#[test]
fn claude() {
    check("claude.tools.json", &tools(Profile::Claude, Target::Desktop));
    let cases = json!([
        case(CLAUDE_DOCS, "screenshot", json!({})),
        case(CLAUDE_DOCS, "left_click", json!({"coordinate": [640, 60]})),
        case(CLAUDE_DOCS, "left_click", json!({"coordinate": [500, 300], "text": "shift"})),
        case(CLAUDE_DOCS, "left_click", json!({})),
        case(CLAUDE_DOCS, "left_click_drag", json!({"start_coordinate": [200, 300], "coordinate": [600, 300]})),
        case(CLAUDE_DOCS, "scroll", json!({"coordinate": [500, 400], "scroll_direction": "down", "scroll_amount": 3})),
        case(CLAUDE_DOCS, "key", json!({"text": "Tab", "repeat": 4})),
        case(CLAUDE_DOCS, "key", json!({"text": "ctrl+s"})),
        case(CLAUDE_DOCS, "zoom", json!({"region": [100, 200, 400, 350]})),
        case(CLAUDE_DOCS, "cursor_position", json!({})),
        case(CLAUDE_DOCS, "type", json!({"text": "pictures of cats"})),
        case(SILT, "right_click", json!({"coordinate": [10, 20]})),
        case(SILT, "middle_click", json!({"coordinate": [10, 20]})),
        case(SILT, "double_click", json!({"coordinate": [10, 20]})),
        case(SILT, "triple_click", json!({"coordinate": [10, 20], "text": "ctrl+shift"})),
        case(SILT, "mouse_move", json!({"coordinate": [10, 20]})),
        case(SILT, "left_mouse_down", json!({})),
        case(SILT, "left_mouse_up", json!({})),
        case(SILT, "hold_key", json!({"text": "shift", "duration": 1.5})),
        case(SILT, "wait", json!({"duration": 2})),
        case(SILT, "left_click", json!({"coordinate": [1280, 10]})),
        case(SILT, "left_click", json!({"coordinate": [10, 10], "text": "a"})),
        case(SILT, "key", json!({"text": "ctrl+banana"})),
        case(SILT, "scroll", json!({"scroll_direction": "sideways", "scroll_amount": 3})),
        case(SILT, "wait", json!({"duration": 301})),
        case(SILT, "computer", json!({"action": "screenshot"})),
    ]);
    check("claude.calls.json", &calls(Profile::Claude, (1280, 800), Target::Desktop, &cases));
}

#[test]
fn openai() {
    check("openai.tools.json", &tools(Profile::OpenAi, Target::Desktop));
    let batch = |actions: Value| json!({"actions": actions});
    let cases = json!([
        case(OPENAI_DOCS, "computer", batch(json!([{"type": "screenshot"}]))),
        case(
            OPENAI_DOCS,
            "computer",
            batch(json!([
                {"type": "click", "button": "left", "x": 405, "y": 157},
                {"type": "type", "text": "penguin"},
            ]))
        ),
        case(OPENAI_DOCS, "computer", batch(json!([{"type": "click", "button": "left", "x": 405, "y": 157, "keys": ["SHIFT"]}]))),
        case(OPENAI_DOCS, "computer", batch(json!([{"type": "keypress", "keys": ["CTRL", "A"]}]))),
        case(
            OPENAI_DOCS,
            "computer",
            batch(json!([
                {"type": "double_click", "x": 100, "y": 200},
                {"type": "drag", "path": [{"x": 10, "y": 10}, {"x": 50, "y": 60}, [90, 100]]},
                {"type": "move", "x": 300, "y": 300},
                {"type": "scroll", "x": 640, "y": 400, "scroll_x": 0, "scroll_y": 300},
                {"type": "click", "button": "wheel", "x": 1, "y": 2},
                {"type": "wait"},
            ]))
        ),
        case(SILT, "computer", batch(json!([{"type": "click", "button": "banana", "x": 1, "y": 2}]))),
        case(SILT, "computer", batch(json!([{"type": "drag", "path": [{"x": 1, "y": 2}]}]))),
        case(SILT, "computer", batch(json!([]))),
        case(SILT, "screenshot", json!({})),
    ]);
    check("openai.calls.json", &calls(Profile::OpenAi, (1280, 800), Target::Desktop, &cases));
}

#[test]
fn gemini() {
    check("gemini.tools.json", &tools(Profile::Gemini, Target::Desktop));
    check("gemini.browser.tools.json", &tools(Profile::Gemini, Target::Browser));
    let intent = |mut args: Value, why: &str| {
        args["intent"] = json!(why);
        args
    };
    let cases = json!([
        case(GEMINI_DOCS, "click", intent(json!({"x": 450, "y": 120}), "Click the search box to type a query.")),
        case(GEMINI_DOCS, "type", intent(json!({"text": "penguins", "press_enter": true}), "Search for penguins.")),
        case(GEMINI_DOCS, "scroll", intent(json!({"x": 500, "y": 500, "direction": "down"}), "Read further.")),
        case(
            GEMINI_DOCS,
            "scroll",
            intent(json!({"x": 500, "y": 500, "direction": "left", "magnitude_in_pixels": 800}), "See the left column.")
        ),
        case(
            GEMINI_DOCS,
            "drag_and_drop",
            intent(json!({"start_x": 100, "start_y": 100, "end_x": 999, "end_y": 999}), "Move the file.")
        ),
        case(GEMINI_DOCS, "wait", intent(json!({}), "Let the page load.")),
        case(GEMINI_DOCS, "hotkey", intent(json!({"keys": ["Control", "c"]}), "Copy.")),
        case(GEMINI_DOCS, "press_key", intent(json!({"key": "Enter"}), "Submit.")),
        case(GEMINI_DOCS, "key_down", intent(json!({"key": "Shift"}), "Hold shift.")),
        case(GEMINI_DOCS, "key_up", intent(json!({"key": "Shift"}), "Release shift.")),
        case(GEMINI_DOCS, "take_screenshot", intent(json!({}), "Look again.")),
        case(GEMINI_DOCS, "triple_click", intent(json!({"x": 0, "y": 0}), "Select the line.")),
        case(GEMINI_DOCS, "mouse_down", intent(json!({"x": 10, "y": 10}), "Start a selection.")),
        case(GEMINI_DOCS, "mouse_up", intent(json!({"x": 20, "y": 10}), "End it.")),
        case(SILT, "navigate", intent(json!({"url": "https://example.com"}), "Desktops have no address bar.")),
        case(SILT, "click", intent(json!({"x": -4, "y": 10}), "Off the grid.")),
    ]);
    check("gemini.calls.json", &calls(Profile::Gemini, (1280, 800), Target::Desktop, &cases));
    let browser = json!([
        case(GEMINI_DOCS, "navigate", intent(json!({"url": "https://example.com"}), "Open the site.")),
        case(GEMINI_DOCS, "go_back", intent(json!({}), "Back.")),
        case(GEMINI_DOCS, "go_forward", intent(json!({}), "Forward.")),
    ]);
    check("gemini.browser.calls.json", &calls(Profile::Gemini, (1280, 800), Target::Browser, &browser));
}

#[test]
fn agnostic() {
    check("agnostic.tools.json", &tools(Profile::Agnostic, Target::Desktop));
    let batch = |actions: Value| json!({"actions": actions});
    let cases = json!([
        case(HYBRID_DOCS, "gui", batch(json!([{"type": "screenshot"}]))),
        case(HYBRID_DOCS, "gui", batch(json!([{"type": "zoom", "region": [600, 60, 680, 100]}]))),
        case(HYBRID_DOCS, "gui", batch(json!([{"type": "type", "text": "hello"}, {"type": "keypress", "keys": ["ENTER"]}]))),
        case(
            HYBRID_DOCS,
            "gui",
            batch(json!([
                {"type": "click", "x": 405, "y": 157, "keys": ["CTRL"]},
                {"type": "drag", "path": [{"x": 10, "y": 10}, {"x": 50, "y": 60}]},
                {"type": "scroll", "x": 640, "y": 400, "scroll_y": -250},
                {"type": "wait"},
                {"type": "wait", "until": "settled", "timeout_ms": 3000},
                {"type": "screenshot"},
            ]))
        ),
        case(HYBRID_DOCS, "ax", json!({"mode": "observe"})),
        case(HYBRID_DOCS, "ax", json!({"mode": "act", "actions": [{"type": "click", "ref": "r12"}]})),
        case(SILT, "ax", json!({"mode": "act", "actions": [{"type": "set_value", "ref": "r1"}]})),
        case(SILT, "gui", batch(json!([{"type": "wait", "until": "settled", "timeout_ms": 20000}, {"type": "wait"}]))),
        case(SILT, "gui", batch(json!([{"type": "click", "x": 1, "y": 2, "keys": ["A"]}]))),
        case(SILT, "gui", batch(json!([{"type": "scroll", "x": 1, "y": 2}]))),
    ]);
    check("agnostic.calls.json", &calls(Profile::Agnostic, (1280, 800), Target::Desktop, &cases));
}

const QWEN_DOCS: &str = "QwenLM cookbooks computer_use";

/// The calls Qwen-Agent's cookbooks show, on either grid: the same
/// arguments land on the canvas differently.
fn qwen_cases() -> Value {
    let call = |source: &str, arguments: Value| case(source, "computer_use", arguments);
    json!([
        call(SILT, json!({"action": "screenshot"})),
        call(QWEN_DOCS, json!({"action": "left_click", "coordinate": [500, 300]})),
        call(QWEN_DOCS, json!({"action": "type", "text": "penguins"})),
        call(QWEN_DOCS, json!({"action": "key", "keys": ["ctrl", "s"]})),
        call(QWEN_DOCS, json!({"action": "mouse_move", "coordinate": [100, 200]})),
        call(QWEN_DOCS, json!({"action": "left_click_drag", "coordinate": [700, 400]})),
        call(QWEN_DOCS, json!({"action": "right_click", "coordinate": [10, 20]})),
        call(QWEN_DOCS, json!({"action": "double_click", "coordinate": [10, 20]})),
        call(QWEN_DOCS, json!({"action": "triple_click", "coordinate": [10, 20]})),
        call(QWEN_DOCS, json!({"action": "middle_click"})),
        call(QWEN_DOCS, json!({"action": "scroll", "pixels": -5, "coordinate": [640, 400]})),
        call(QWEN_DOCS, json!({"action": "hscroll", "pixels": 3})),
        call(QWEN_DOCS, json!({"action": "wait", "time": 2})),
        call(QWEN_DOCS, json!({"action": "terminate", "status": "success"})),
        call(QWEN_DOCS, json!({"action": "answer", "text": "42"})),
        call(SILT, json!({"action": "left_click", "coordinate": [1000, 1000]})),
        call(SILT, json!({"action": "scroll", "pixels": 9000})),
        call(SILT, json!({"action": "fly"})),
        call(SILT, json!({"action": "mouse_move"})),
        call(SILT, json!({"action": "key", "keys": ["ctrl", "banana"]})),
        case(SILT, "gui", json!({"actions": [{"type": "screenshot"}]})),
    ])
}

#[test]
fn qwen() {
    check("qwen.tools.json", &tools(Profile::Qwen, Target::Desktop));
    check("qwen.calls.json", &calls(Profile::Qwen, (1920, 1200), Target::Desktop, &qwen_cases()));
}

#[test]
fn qwen_pixels() {
    check("qwen-pixels.tools.json", &tools(Profile::QwenPixels, Target::Desktop));
    check("qwen-pixels.calls.json", &calls(Profile::QwenPixels, (1920, 1200), Target::Desktop, &qwen_cases()));
}
