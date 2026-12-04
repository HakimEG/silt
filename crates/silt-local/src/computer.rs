//! `local`'s computer tools (ADR 0161): since Silt builds this agent's
//! requests, the model gets them as function calls in the format its family
//! was trained on, rather than through an MCP server it doesn't read. Each
//! call goes to the daemon, which runs every agent's computer calls on the
//! thread's desktop the same way.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use silt_computer::{Profile, Target};

use crate::conversation::Image;
use crate::model::Listed;

/// What runs one call: the profile, the tool and its arguments in, an MCP
/// `tools/call` result out.
pub type Run = Arc<dyn Fn(Profile, String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync>;

/// Which format the run's tools take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The model's family's, by its architecture.
    Auto,
    /// The workspace's rules chose one.
    Fixed(Profile),
}

impl Choice {
    /// `auto`, or a profile's name, as the daemon passes it.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "auto" => Some(Self::Auto),
            name => name.parse().ok().map(Self::Fixed),
        }
    }
}

/// The run's computer: how its format is chosen, the tools Silt adds to
/// every profile's, and where calls go.
#[derive(Clone)]
pub struct Computer {
    pub choice: Choice,
    /// MCP tools offered beside the profile's, such as `launch`.
    pub extra: Vec<Value>,
    pub run: Run,
}

impl std::fmt::Debug for Computer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Computer").field("choice", &self.choice).field("extra", &self.extra.len()).finish_non_exhaustive()
    }
}

impl Computer {
    /// The format `model` gets.
    pub fn profile(&self, model: &Listed) -> Profile {
        match self.choice {
            Choice::Fixed(profile) => profile,
            Choice::Auto => Profile::of_local_model(model.architecture.as_deref(), &model.name_or_id()),
        }
    }

    /// The MCP tools `profile` lists, with Silt's own after them.
    fn listed(&self, profile: Profile) -> Vec<Value> {
        let mut listed: Vec<Value> = serde_json::to_value(profile.tools(Target::Desktop))
            .ok()
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default();
        listed.extend(self.extra.iter().cloned());
        listed
    }

    /// The tools as OpenAI's API takes them.
    pub fn definitions(&self, profile: Profile) -> Vec<Value> {
        self.listed(profile).iter().map(function).collect()
    }

    /// Whether `name` is one of this run's computer tools in `profile`.
    pub fn offers(&self, profile: Profile, name: &str) -> bool {
        self.listed(profile).iter().any(|tool| tool["name"] == name)
    }
}

/// An MCP tool as an OpenAI function.
fn function(tool: &Value) -> Value {
    json!({"type": "function", "function": {
        "name": tool["name"],
        "description": tool["description"],
        "parameters": tool["inputSchema"],
    }})
}

/// The tool that runs a command, which asks as `run` does.
pub const LAUNCH: &str = "launch";

/// What a computer call came to, for the model and the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub images: Vec<Image>,
    pub failed: bool,
}

/// Reads an MCP `tools/call` result.
pub fn answer(result: &Value) -> Answer {
    let mut said = Vec::new();
    let mut images = Vec::new();
    for block in result["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => said.push(block["text"].as_str().unwrap_or_default().to_owned()),
            Some("image") => {
                let (Some(data), Some(mime)) = (block["data"].as_str(), block["mimeType"].as_str()) else {
                    continue;
                };
                // Only what decodes is passed on to the model.
                if STANDARD.decode(data).is_ok() {
                    images.push(Image { mime: mime.to_owned(), data: data.to_owned() });
                }
            }
            _ => {}
        }
    }
    let mut text = said.join("\n");
    if text.is_empty() {
        text = if images.is_empty() { "Done.".to_owned() } else { "The screen now:".to_owned() };
    }
    Answer { text, images, failed: result["isError"].as_bool().unwrap_or_default() }
}

/// How a computer call is shown to the person: its tool, and its action
/// when the format names one.
pub fn title(name: &str, arguments: &str) -> String {
    let input: Value = serde_json::from_str(arguments).unwrap_or_default();
    let action = input["action"].as_str().or_else(|| input["actions"][0]["type"].as_str()).or_else(|| input["mode"].as_str());
    match (name, action) {
        (LAUNCH, _) => format!("Launch {}", input["command"].as_str().unwrap_or_default()),
        (_, Some(action)) => format!("Computer: {action}"),
        _ => format!("Computer: {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn computer(choice: Choice) -> Computer {
        let launch = json!({"name": LAUNCH, "description": "Start a program", "inputSchema": {"type": "object"}});
        Computer { choice, extra: vec![launch], run: Arc::new(|_, _, _| Box::pin(async { Ok(Value::Null) })) }
    }

    fn model(name: &str, architecture: Option<&str>) -> Listed {
        Listed { id: "m".into(), name: name.into(), context: 4096, vision: true, architecture: architecture.map(str::to_owned) }
    }

    #[test]
    fn the_format_is_the_models_familys_unless_the_rules_chose_one() {
        let auto = computer(Choice::Auto);
        assert_eq!(auto.profile(&model("Qwen3 VL 8B", Some("qwen3vl"))), Profile::Qwen);
        assert_eq!(auto.profile(&model("UI-TARS 1.5 7B", Some("qwen2vl"))), Profile::QwenPixels);
        assert_eq!(auto.profile(&model("Gemma 3", Some("gemma3"))), Profile::Agnostic);
        assert_eq!(computer(Choice::Fixed(Profile::Claude)).profile(&model("Qwen3 VL", None)), Profile::Claude);
        assert_eq!(Choice::parse("auto"), Some(Choice::Auto));
        assert_eq!(Choice::parse("qwen-pixels"), Some(Choice::Fixed(Profile::QwenPixels)));
        assert_eq!(Choice::parse("nope"), None);
    }

    #[test]
    fn the_tools_are_functions_and_never_shadow_locals_own() {
        let qwen = computer(Choice::Auto).definitions(Profile::Qwen);
        let names: Vec<&str> = qwen.iter().filter_map(|tool| tool["function"]["name"].as_str()).collect();
        assert_eq!(names, ["computer_use", "ax", LAUNCH]);
        assert_eq!(qwen[0]["type"], "function");
        assert_eq!(qwen[0]["function"]["parameters"]["required"], json!(["action"]));
        let own = crate::tools::definitions();
        for profile in [Profile::Claude, Profile::OpenAi, Profile::Gemini, Profile::Agnostic, Profile::Qwen] {
            for tool in own.as_array().into_iter().flatten() {
                assert!(!computer(Choice::Auto).offers(profile, tool["function"]["name"].as_str().unwrap_or_default()));
            }
        }
    }

    #[test]
    fn an_answer_keeps_its_text_and_images() {
        let png = STANDARD.encode(b"png");
        let read = answer(&json!({"content": [
            {"type": "text", "text": "Done."},
            {"type": "image", "data": png, "mimeType": "image/png"},
            {"type": "image", "data": "!!", "mimeType": "image/png"},
        ], "isError": false}));
        assert_eq!(
            read,
            Answer { text: "Done.".into(), images: vec![Image { mime: "image/png".into(), data: png }], failed: false }
        );
        assert!(answer(&json!({"content": [{"type": "text", "text": "Error: no"}], "isError": true})).failed);
    }

    #[test]
    fn a_calls_title_names_its_action() {
        assert_eq!(title("computer_use", r#"{"action":"left_click","coordinate":[1,2]}"#), "Computer: left_click");
        assert_eq!(title("gui", r#"{"actions":[{"type":"screenshot"}]}"#), "Computer: screenshot");
        assert_eq!(title("ax", r#"{"mode":"observe"}"#), "Computer: observe");
        assert_eq!(title("screenshot", "{}"), "Computer: screenshot");
        assert_eq!(title(LAUNCH, r#"{"command":"xterm"}"#), "Launch xterm");
    }
}
