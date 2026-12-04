//! Profiles: each mirrors one model family's native computer tool through
//! MCP (ADR 0161). A profile lists the tools, parses their calls into
//! [`Action`]s and shapes what ran into their answers. The workspace's rules
//! choose it by these names (`claude`, `openai`, `gemini`, `agnostic`), once per
//! run, so the tool list stays byte-identical and the prompt cache holds.
//! The `local` agent, whose requests Silt builds, also offers Qwen's own
//! (`qwen`, `qwen-pixels`) as function calls, chosen by its model.

mod agnostic;
mod ax;
mod claude;
mod gemini;
mod openai;
mod qwen;

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::action::{Action, MAX_DURATION};
use crate::frame::{Frame, FrameError, Grid, Point, View};
use crate::mcp::{Tool, ToolResult};
use crate::run::Outcome;

pub use claude::HALT as CLAUDE_HALT;

/// Silt's accessibility tool, offered by every profile.
pub const AX_TOOL: &str = "ax";

/// The most actions one batched call carries.
pub const MAX_BATCH: usize = 64;

/// Wheel notches are this many pixels, for formats that scroll by pixels;
/// the reference clients round the same way.
const PIXELS_PER_NOTCH: f64 = 100.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Anthropic's `computer_toolset_20260801`.
    Claude,
    /// OpenAI's `{"type": "computer"}`.
    OpenAi,
    /// Google's Interactions API `computer_use`.
    Gemini,
    /// After microsoft/Hybrid-Computer-Use, for models without a format.
    Agnostic,
    /// Qwen's `computer_use` on Qwen3-VL's 0–1000 grid.
    Qwen,
    /// Qwen's `computer_use` in pixels, as Qwen2.5-VL and UI-TARS-1.5 answer.
    #[serde(rename = "qwen-pixels")]
    QwenPixels,
}

/// What the desktop shows, which decides whether browser-only actions are
/// offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    #[default]
    Desktop,
    Browser,
}

/// One tool call, parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub tool: String,
    pub actions: Vec<Action>,
    /// Gemini's one-line reason for the action.
    pub intent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CallError {
    #[error("no tool is named {0:?}")]
    UnknownTool(String),
    #[error("{path}: {message}")]
    Invalid { path: String, message: String },
}

impl CallError {
    fn invalid(path: impl Into<String>, message: impl fmt::Display) -> Self {
        CallError::Invalid { path: path.into(), message: message.to_string() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no profile is named {0:?}: claude, openai, gemini, agnostic, qwen or qwen-pixels")]
pub struct UnknownProfile(String);

impl FromStr for Profile {
    type Err = UnknownProfile;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "claude" => Profile::Claude,
            "openai" => Profile::OpenAi,
            "gemini" => Profile::Gemini,
            "agnostic" => Profile::Agnostic,
            "qwen" => Profile::Qwen,
            "qwen-pixels" => Profile::QwenPixels,
            _ => return Err(UnknownProfile(s.to_owned())),
        })
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Profile::Claude => "claude",
            Profile::OpenAi => "openai",
            Profile::Gemini => "gemini",
            Profile::Agnostic => "agnostic",
            Profile::Qwen => "qwen",
            Profile::QwenPixels => "qwen-pixels",
        })
    }
}

impl Profile {
    pub const fn grid(self) -> Grid {
        match self {
            Profile::Gemini | Profile::Qwen => Grid::Normalized(1000),
            Profile::Claude | Profile::OpenAi | Profile::Agnostic | Profile::QwenPixels => Grid::Pixels,
        }
    }

    /// The format a local model was trained on, by its GGUF architecture,
    /// else its name: Qwen's for Qwen-VL models and UI-TARS, which is
    /// Qwen2.5-VL's, else Agnostic.
    pub fn of_local_model(architecture: Option<&str>, name: &str) -> Profile {
        let architecture = architecture.unwrap_or_default().to_ascii_lowercase();
        let name = name.to_ascii_lowercase().replace(['_', ' ', '.'], "-");
        if architecture.starts_with("qwen3vl") || name.contains("qwen3-vl") {
            Profile::Qwen
        } else if architecture == "qwen2vl" || ["qwen2-5-vl", "qwen2-vl", "ui-tars"].iter().any(|family| name.contains(family)) {
            Profile::QwenPixels
        } else {
            Profile::Agnostic
        }
    }

    /// The tools to list, `ax` last.
    pub fn tools(self, target: Target) -> Vec<Tool> {
        let mut tools = match self {
            Profile::Claude => claude::tools(),
            Profile::OpenAi => openai::tools(),
            Profile::Gemini => gemini::tools(target),
            Profile::Agnostic => agnostic::tools(),
            Profile::Qwen | Profile::QwenPixels => qwen::tools(self.grid()),
        };
        tools.push(ax::tool());
        tools
    }

    pub fn parse(self, tool: &str, args: &Value, frame: &Frame, target: Target) -> Result<Call, CallError> {
        let args = Args::new(args)?;
        let (actions, intent) = if tool == AX_TOOL {
            (ax::parse(&args)?, None)
        } else {
            match self {
                Profile::Claude => (claude::parse(tool, &args, frame)?, None),
                Profile::OpenAi if tool == openai::TOOL => (openai::parse(&args, frame)?, None),
                Profile::Gemini => gemini::parse(tool, &args, frame, target)?,
                Profile::Agnostic if tool == agnostic::TOOL => (agnostic::parse(&args, frame)?, None),
                Profile::Qwen | Profile::QwenPixels if tool == qwen::TOOL => (qwen::parse(&args, frame)?, None),
                Profile::OpenAi | Profile::Agnostic | Profile::Qwen | Profile::QwenPixels => {
                    return Err(CallError::UnknownTool(tool.to_owned()));
                }
            }
        };
        Ok(Call { tool: tool.to_owned(), actions, intent })
    }

    /// Whether answers to `tool` list the windows, so the run should fetch
    /// them.
    pub fn lists_windows(self, tool: &str) -> bool {
        tool == AX_TOOL || self == Profile::Agnostic
    }

    pub fn answer(self, call: &Call, outcome: &Outcome, frame: &Frame) -> ToolResult {
        if call.tool == AX_TOOL {
            return agnostic::answer(outcome);
        }
        match self {
            Profile::Claude => claude::answer(outcome, frame),
            Profile::OpenAi => openai::answer(outcome),
            Profile::Gemini => gemini::answer(outcome),
            Profile::Agnostic => agnostic::answer(outcome),
            Profile::Qwen | Profile::QwenPixels => qwen::answer(outcome),
        }
    }

    /// The answer to a call that didn't parse.
    pub fn invalid(self, tool: &str, error: &CallError) -> ToolResult {
        if tool == AX_TOOL || self == Profile::Agnostic {
            return agnostic::invalid(error);
        }
        match self {
            Profile::Gemini => gemini::invalid(error),
            _ => ToolResult::error(format!("Error: {error}")),
        }
    }
}

/// A call's arguments, read with errors that name the field.
pub(crate) struct Args<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Args<'a> {
    fn new(value: &'a Value) -> Result<Self, CallError> {
        static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
        match value {
            Value::Object(map) => Ok(Self { map, path: String::new() }),
            Value::Null => Ok(Self { map: EMPTY.get_or_init(Map::new), path: String::new() }),
            _ => Err(CallError::invalid("arguments", "must be an object")),
        }
    }

    fn nested(value: &'a Value, path: String) -> Result<Self, CallError> {
        match value {
            Value::Object(map) => Ok(Self { map, path }),
            _ => Err(CallError::invalid(path, "must be an object")),
        }
    }

    fn path(&self, key: &str) -> String {
        if self.path.is_empty() { key.to_owned() } else { format!("{}.{key}", self.path) }
    }

    fn invalid(&self, key: &str, message: impl fmt::Display) -> CallError {
        CallError::invalid(self.path(key), message)
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }

    fn required(&self, key: &str) -> Result<&'a Value, CallError> {
        self.get(key).ok_or_else(|| self.invalid(key, "is required"))
    }

    fn str(&self, key: &str) -> Result<Option<&'a str>, CallError> {
        self.get(key).map(|v| v.as_str().ok_or_else(|| self.invalid(key, "must be a string"))).transpose()
    }

    fn string(&self, key: &str) -> Result<&'a str, CallError> {
        self.str(key)?.ok_or_else(|| self.invalid(key, "is required"))
    }

    fn number(&self, key: &str) -> Result<Option<f64>, CallError> {
        self.get(key)
            .map(|v| v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| self.invalid(key, "must be a number")))
            .transpose()
    }

    fn require_number(&self, key: &str) -> Result<f64, CallError> {
        self.number(key)?.ok_or_else(|| self.invalid(key, "is required"))
    }

    /// A whole number in `range`, or `default`.
    fn int(&self, key: &str, range: std::ops::RangeInclusive<i64>, default: Option<i64>) -> Result<i64, CallError> {
        let Some(n) = self.number(key)? else {
            return default.ok_or_else(|| self.invalid(key, "is required"));
        };
        #[expect(clippy::cast_possible_truncation, reason = "checked whole and in range below")]
        let whole = n as i64;
        #[expect(clippy::cast_precision_loss, reason = "a round trip check")]
        if whole as f64 != n || !range.contains(&whole) {
            return Err(self.invalid(key, format!("must be a whole number from {} to {}", range.start(), range.end())));
        }
        Ok(whole)
    }

    fn bool(&self, key: &str) -> Result<bool, CallError> {
        self.get(key)
            .map(|v| v.as_bool().ok_or_else(|| self.invalid(key, "must be true or false")))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn array(&self, key: &str) -> Result<&'a [Value], CallError> {
        self.required(key)?.as_array().map(Vec::as_slice).ok_or_else(|| self.invalid(key, "must be an array"))
    }

    /// The objects of array `key`, between 1 and `max` of them.
    fn items(&self, key: &str, max: usize) -> Result<Vec<Args<'a>>, CallError> {
        let items = self.array(key)?;
        if items.is_empty() || items.len() > max {
            return Err(self.invalid(key, format!("must hold 1 to {max} items")));
        }
        items.iter().enumerate().map(|(i, v)| Args::nested(v, format!("{}[{i}]", self.path(key)))).collect()
    }

    fn strings(&self, key: &str) -> Result<Vec<&'a str>, CallError> {
        self.array(key)?.iter().map(|v| v.as_str().ok_or_else(|| self.invalid(key, "must hold strings"))).collect()
    }

    /// An `[a, b, …]` of `N` numbers.
    fn numbers<const N: usize>(&self, key: &str) -> Result<Option<[f64; N]>, CallError> {
        let Some(v) = self.get(key) else {
            return Ok(None);
        };
        let wrong = || self.invalid(key, format!("must be an array of {N} numbers"));
        let items = v.as_array().filter(|a| a.len() == N).ok_or_else(wrong)?;
        let mut out = [0.0; N];
        for (o, item) in out.iter_mut().zip(items) {
            *o = item.as_f64().filter(|n| n.is_finite()).ok_or_else(wrong)?;
        }
        Ok(Some(out))
    }

    /// A `[x, y]` coordinate in the model's grid, on the canvas.
    fn coordinate(&self, key: &str, frame: &Frame) -> Result<Option<Point>, CallError> {
        self.numbers::<2>(key)?.map(|[x, y]| point(frame, x, y).map_err(|e| self.invalid(key, e))).transpose()
    }

    /// Separate `x` and `y` fields.
    fn xy(&self, x: &str, y: &str, frame: &Frame) -> Result<Point, CallError> {
        let (px, py) = (self.require_number(x)?, self.require_number(y)?);
        point(frame, px, py).map_err(|e| self.invalid(x, e))
    }

    fn seconds(&self, key: &str, default: Option<f64>) -> Result<Duration, CallError> {
        let s = match self.number(key)? {
            Some(s) => s,
            None => default.ok_or_else(|| self.invalid(key, "is required"))?,
        };
        if !(0.0..=MAX_DURATION.as_secs_f64()).contains(&s) {
            return Err(self.invalid(key, format!("must be from 0 to {} seconds", MAX_DURATION.as_secs())));
        }
        Ok(Duration::from_secs_f64(s))
    }
}

fn point(frame: &Frame, x: f64, y: f64) -> Result<Point, FrameError> {
    frame.to_canvas(x, y, View::Full)
}

/// Wheel notches for a scroll of `pixels`: at least one when it isn't 0.
fn notches(pixels: f64) -> i32 {
    if pixels == 0.0 {
        return 0;
    }
    #[expect(clippy::cast_possible_truncation, reason = "clamped to a sane range")]
    let n = (pixels / PIXELS_PER_NOTCH).round().clamp(-100.0, 100.0) as i32;
    if n == 0 { pixels.signum() as i32 } else { n }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for p in [Profile::Claude, Profile::OpenAi, Profile::Gemini, Profile::Agnostic, Profile::Qwen, Profile::QwenPixels] {
            assert_eq!(p.to_string().parse::<Profile>().unwrap(), p);
            assert_eq!(serde_json::to_value(p).unwrap(), Value::String(p.to_string()));
        }
        assert!("gpt".parse::<Profile>().is_err());
    }

    #[test]
    fn a_local_models_format_is_its_familys() {
        assert_eq!(Profile::of_local_model(Some("qwen3vl"), "Qwen3 VL 8B Instruct"), Profile::Qwen);
        assert_eq!(Profile::of_local_model(Some("qwen3vlmoe"), "x"), Profile::Qwen);
        assert_eq!(Profile::of_local_model(None, "Qwen3-VL-30B-A3B-Instruct-Q4_K_M"), Profile::Qwen);
        assert_eq!(Profile::of_local_model(Some("qwen2vl"), "Qwen2.5 VL 7B Instruct"), Profile::QwenPixels);
        assert_eq!(Profile::of_local_model(None, "Qwen2.5-VL-7B-Instruct-Q4_K_M"), Profile::QwenPixels);
        assert_eq!(Profile::of_local_model(None, "UI-TARS-1.5-7B.Q4_K_M"), Profile::QwenPixels);
        assert_eq!(Profile::of_local_model(Some("gemma3"), "Gemma 3 27B"), Profile::Agnostic);
        assert_eq!(Profile::of_local_model(Some("qwen3"), "Qwen3 8B"), Profile::Agnostic, "a Qwen without vision");
    }

    #[test]
    fn scroll_pixels_to_notches() {
        assert_eq!(notches(0.0), 0);
        assert_eq!(notches(300.0), 3);
        assert_eq!(notches(-20.0), -1);
        assert_eq!(notches(1e9), 100);
    }
}
