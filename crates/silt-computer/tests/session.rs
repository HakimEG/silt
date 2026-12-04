//! The rules as each profile's calls meet them: halts, stale screens, loop
//! hints, accessibility refs, and what zooms and settling capture.

use std::time::Duration;

use serde_json::{Value, json};
use silt_computer::fake::{FakeComputer, pattern};
use silt_computer::{
    AxNode, AxVerb, CLAUDE_HALT, Computer, Content, DEFAULT_CANVAS, Input, Profile, Session, Size, Target, ToolResult,
};

struct Desk {
    profile: Profile,
    desktop: FakeComputer,
    session: Session,
}

impl Desk {
    fn new(profile: Profile, width: u32, height: u32, scale: f64) -> Self {
        let desktop = FakeComputer::new(width, height, scale);
        let session = Session::new(desktop.display(), DEFAULT_CANVAS, profile.grid());
        Self { profile, desktop, session }
    }

    fn call(&mut self, tool: &str, args: Value) -> ToolResult {
        let call = self
            .profile
            .parse(tool, &args, self.session.frame(), Target::Desktop)
            .unwrap_or_else(|e| panic!("{tool} {args}: {e}"));
        let outcome = self.session.run(&mut self.desktop, &call.actions, self.profile.lists_windows(tool));
        self.profile.answer(&call, &outcome, self.session.frame())
    }

    /// The screen changes on its own, as when a dialog opens.
    fn change_screen(&mut self, seed: u32) {
        self.desktop.screen = pattern(self.desktop.display.physical, seed);
    }
}

fn text(result: &ToolResult) -> Vec<&str> {
    result
        .content
        .iter()
        .filter_map(|c| match c {
            Content::Text { text } => Some(text.as_str()),
            Content::Image { .. } => None,
        })
        .collect()
}

fn images(result: &ToolResult) -> usize {
    result.content.iter().filter(|c| matches!(c, Content::Image { .. })).count()
}

fn envelope(result: &ToolResult) -> Value {
    serde_json::from_str(text(result)[0]).unwrap()
}

#[test]
fn claude_refuses_input_before_a_look_with_its_halt_text() {
    let mut d = Desk::new(Profile::Claude, 1280, 800, 1.0);
    let r = d.call("left_click", json!({"coordinate": [10, 10]}));
    assert!(r.is_error);
    assert_eq!(text(&r), [CLAUDE_HALT]);
    assert!(d.desktop.inputs.is_empty());
    assert_eq!(images(&d.call("screenshot", json!({}))), 1);
    assert!(!d.call("left_click", json!({"coordinate": [10, 10]})).is_error);
    assert_eq!(d.desktop.inputs.len(), 3);
}

#[test]
fn claude_halts_after_a_failure_until_a_screenshot() {
    let mut d = Desk::new(Profile::Claude, 1280, 800, 1.0);
    d.call("screenshot", json!({}));
    d.desktop.fail = Some("the X server went away".to_owned());
    let r = d.call("left_click", json!({"coordinate": [10, 10]}));
    assert_eq!(text(&r), ["Error: the X server went away"]);
    for (tool, args) in
        [("type", json!({"text": "hi"})), ("key", json!({"text": "Return"})), ("left_click", json!({"coordinate": [10, 10]}))]
    {
        let r = d.call(tool, args);
        assert!(r.is_error, "{tool}");
        assert_eq!(text(&r), [CLAUDE_HALT], "{tool}");
    }
    assert!(d.desktop.inputs.is_empty());
    // Looks still run, and the cursor's position isn't input.
    assert!(!d.call("cursor_position", json!({})).is_error);
    assert!(!d.call("zoom", json!({"region": [0, 0, 100, 100]})).is_error);
    assert!(!d.call("type", json!({"text": "hi"})).is_error);
    assert_eq!(d.desktop.inputs, [Input::Text("hi".to_owned())]);
}

#[test]
fn a_screen_that_changed_on_its_own_is_stale() {
    let mut d = Desk::new(Profile::Claude, 1280, 800, 1.0);
    d.call("screenshot", json!({}));
    d.change_screen(5);
    assert_eq!(text(&d.call("left_click", json!({"coordinate": [10, 10]}))), [CLAUDE_HALT]);
    d.call("screenshot", json!({}));
    assert!(!d.call("left_click", json!({"coordinate": [10, 10]})).is_error);
}

#[test]
fn the_models_own_changes_are_not_stale() {
    let mut d = Desk::new(Profile::Claude, 1280, 800, 1.0);
    d.call("screenshot", json!({}));
    d.desktop.next_screen = Some(pattern(d.desktop.display.physical, 7));
    assert!(!d.call("left_click", json!({"coordinate": [10, 10]})).is_error);
    assert!(!d.call("type", json!({"text": "after"})).is_error);
}

#[test]
fn openai_batch_stops_its_input_at_a_failure_and_still_answers_with_the_screen() {
    let mut d = Desk::new(Profile::OpenAi, 1280, 800, 1.0);
    d.call("computer", json!({"actions": [{"type": "screenshot"}]}));
    d.desktop.fail = Some("no such window".to_owned());
    let r = d.call(
        "computer",
        json!({"actions": [
            {"type": "click", "button": "left", "x": 10, "y": 10},
            {"type": "type", "text": "never typed"},
        ]}),
    );
    assert!(r.is_error);
    assert_eq!(text(&r), ["Error: action 1 of 3 failed: no such window 1 actions ran."]);
    assert_eq!(images(&r), 1, "the trailing screenshot");
    assert!(d.desktop.inputs.is_empty());
    // That screenshot lifted the halt.
    let r = d.call("computer", json!({"actions": [{"type": "type", "text": "now"}]}));
    assert!(!r.is_error, "{r:?}");
}

#[test]
fn gemini_answers_a_refusal_as_its_error_json() {
    let mut d = Desk::new(Profile::Gemini, 1280, 800, 1.0);
    let r = d.call("click", json!({"x": 500, "y": 500, "intent": "Click."}));
    assert!(r.is_error);
    let result: Value = serde_json::from_str(text(&r)[0]).unwrap();
    assert!(result["error"].as_str().unwrap().starts_with("Not executed"));
    assert_eq!(images(&r), 1, "the screenshot after it, which lifts the halt");
    assert!(!d.call("click", json!({"x": 500, "y": 500, "intent": "Click."})).is_error);
}

#[test]
fn repeated_clicks_on_an_unchanged_screen_earn_a_hint() {
    let mut d = Desk::new(Profile::Claude, 1280, 800, 1.0);
    d.call("screenshot", json!({}));
    for _ in 0..2 {
        assert_eq!(text(&d.call("left_click", json!({"coordinate": [300, 300]}))), ["OK"]);
    }
    let r = d.call("left_click", json!({"coordinate": [320, 310]}));
    assert_eq!(text(&r).len(), 2);
    assert!(text(&r)[1].contains("unchanged"));

    let mut d = Desk::new(Profile::Agnostic, 1280, 800, 1.0);
    d.call("gui", json!({"actions": [{"type": "screenshot"}]}));
    let click = json!({"type": "click", "x": 300, "y": 300});
    let r = d.call("gui", json!({"actions": [click, click, click]}));
    let e = envelope(&r);
    assert_eq!(e["ok"], true);
    assert!(e["hint"].as_str().unwrap().contains("unchanged"));
}

#[test]
fn ax_refs_act_on_the_last_snapshot() {
    let mut d = Desk::new(Profile::Claude, 1280, 800, 1.0);
    let node = |handle: &str, role: &str, name: &str, children| AxNode {
        handle: handle.to_owned(),
        role: role.to_owned(),
        name: name.to_owned(),
        value: None,
        bounds: None,
        states: Vec::new(),
        children,
    };
    d.desktop.tree = node(
        ":1.1",
        "dialog",
        "Export",
        vec![node(":1.4", "entry", "File name", vec![]), node(":1.5", "push button", "Save", vec![])],
    );
    let act = json!({"mode": "act", "actions": [
        {"type": "set_value", "ref": "r2", "value": "q3.csv"},
        {"type": "click", "ref": "r3"},
    ]});
    let e = envelope(&d.call("ax", act.clone()));
    assert_eq!((e["ok"].clone(), e["code"].clone()), (json!(false), json!("frame_stale")));

    let r = d.call("ax", json!({"mode": "observe"}));
    assert_eq!(envelope(&r)["ok"], true);
    assert!(text(&r)[1].contains("push button \"Save\" [r3]"));

    let e = envelope(&d.call("ax", act));
    assert_eq!(e["completed"], 2);
    assert_eq!(
        d.desktop.acted,
        [(":1.4".to_owned(), AxVerb::SetValue, Some("q3.csv".to_owned())), (":1.5".to_owned(), AxVerb::Click, None),]
    );
    let e = envelope(&d.call("ax", json!({"mode": "act", "actions": [{"type": "click", "ref": "r9"}]})));
    assert_eq!(e["code"], "stale_ref");
}

#[test]
fn ax_acts_answer_with_what_changed() {
    let mut d = Desk::new(Profile::Agnostic, 1280, 800, 1.0);
    let node = |handle: &str, role: &str, name: &str| AxNode {
        handle: handle.to_owned(),
        role: role.to_owned(),
        name: name.to_owned(),
        value: None,
        bounds: None,
        states: Vec::new(),
        children: Vec::new(),
    };
    let window = |label: &str, extra: Vec<AxNode>| {
        let mut children = vec![node(":1.5", "push button", "Count"), node(":1.6", "label", label)];
        children.extend(extra);
        AxNode { children, ..node(":1.1", "frame", "Counter") }
    };
    d.desktop.tree = window("clicks: 0", vec![]);
    d.call("ax", json!({"mode": "observe"}));

    d.desktop.next_tree = Some(window("clicks: 1", vec![node(":1.7", "push button", "Reset")]));
    let r = d.call("ax", json!({"mode": "act", "actions": [{"type": "click", "ref": "r2"}]}));
    assert_eq!(envelope(&r)["ok"], true);
    assert_eq!(
        text(&r)[1],
        "~ label \"clicks: 1\" [r3], was label \"clicks: 0\"\n+ push button \"Reset\" [r4] in r1\n"
    );
    let r = d.call("ax", json!({"mode": "act", "actions": [{"type": "click", "ref": "r4"}]}));
    assert_eq!(envelope(&r)["ok"], true, "a ref a diff gave acts like a snapshot's");
    assert_eq!(d.desktop.acted.last().map(|a| a.0.as_str()), Some(":1.7"));

    // The app took the node away without the screen changing: the ref is
    // checked against the live tree, not acted on blind.
    d.desktop.tree = window("clicks: 0", vec![]);
    let e = envelope(&d.call("ax", json!({"mode": "act", "actions": [{"type": "click", "ref": "r4"}]})));
    assert_eq!(e["code"], "stale_ref");
    assert!(e["hint"].as_str().unwrap().contains("gone"), "{e}");

    d.call("ax", json!({"mode": "observe"}));
    let click = json!({"type": "click", "ref": "r2"});
    let r = d.call("ax", json!({"mode": "act", "actions": [click, click, click]}));
    let e = envelope(&r);
    assert!(e["hint"].as_str().unwrap().contains("changed neither"), "{e}");
    assert!(text(&r)[1].contains("No change"));
}

#[test]
fn agnostic_lists_windows() {
    let mut d = Desk::new(Profile::Agnostic, 1280, 800, 1.0);
    d.desktop.windows = vec![silt_computer::Window {
        title: "Untitled — Text Editor".to_owned(),
        app: "gedit".to_owned(),
        bounds: silt_computer::OsRect { x: 0.0, y: 0.0, width: 800.0, height: 600.0 },
        focused: true,
    }];
    let e = envelope(&d.call("gui", json!({"actions": [{"type": "screenshot"}]})));
    assert_eq!(e["windows"], json!([{"ref": "w1", "title": "Untitled — Text Editor", "app": "gedit", "focused": true}]));
}

#[test]
fn zoom_crops_at_full_resolution_on_a_dense_display() {
    // 2560x1600 physical at scale 2: the canvas is 1280x800, and a zoom on
    // 200x100 canvas pixels reads 400x200 physical ones.
    let mut d = Desk::new(Profile::Claude, 2560, 1600, 2.0);
    d.call("screenshot", json!({}));
    let r = d.call("zoom", json!({"region": [100, 100, 300, 200]}));
    let Content::Image { data, .. } = &r.content[0] else {
        panic!("{r:?}");
    };
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    assert_eq!((be(16), be(20)), (400, 200));

    d.call("left_click", json!({"coordinate": [640, 400]}));
    assert_eq!(text(&d.call("cursor_position", json!({}))), ["X=640, Y=400"]);
    let Some(Input::MoveTo(p)) = d.desktop.inputs.first() else {
        panic!("{:?}", d.desktop.inputs);
    };
    assert_eq!((p.x, p.y), (640.5, 400.5), "logical points");
}

#[test]
fn settling_waits_while_the_screen_changes() {
    let mut d = Desk::new(Profile::Claude, 64, 64, 1.0);
    d.call("screenshot", json!({}));
    let before = d.desktop.slept;
    d.call("left_click", json!({"coordinate": [10, 10]}));
    assert_eq!(d.desktop.slept - before, Duration::from_millis(200), "two unchanged captures");
    assert_eq!(d.session.frame().canvas(), Size::new(64, 64));
}
