//! Screenshots of a computer stay on the machine that took them (ADR 0161):
//! a transcript line's screenshot is kept as a local blob, and the line
//! carries a stub in its place, which says what it was and where it is.
//! A stub is an image block whose source is [`SOURCE`] rather than base64.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use silt_types::BlobHash;

/// The image source type of a stub.
pub const SOURCE: &str = "silt_kept";

/// The MCP servers whose tools drive a computer: Silt's own, and Claude
/// Code's built-in one.
const SERVERS: [&str; 2] = ["computer", "computer-use"];

/// What a stub says of the screenshot it stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub media_type: String,
    /// The blob's hash, in hex.
    pub blob: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// The machine that took it, by name.
    pub machine: String,
}

impl Kept {
    pub fn blob(&self) -> Option<BlobHash> {
        self.blob.parse().ok()
    }

    /// What an agent restored on a machine without it reads instead.
    pub fn placeholder(&self) -> String {
        let size = match (self.width, self.height) {
            (Some(width), Some(height)) => format!(", {width}×{height}"),
            _ => String::new(),
        };
        format!("[A screenshot of the computer{size}, kept on {} and not on this machine]", self.machine)
    }
}

/// A screenshot a line carries, as the agent recorded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found<'a> {
    pub media_type: &'a str,
    /// Base64.
    pub data: &'a str,
}

/// Whether a tool, by the name the agent recorded, drives a computer.
pub fn is_computer_tool(name: &str) -> bool {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .is_some_and(|(server, tool)| SERVERS.contains(&server) && !tool.is_empty())
}

/// Whether the agent's transcripts are read for screenshots here.
fn reads(agent: &str) -> bool {
    agent == crate::claude::AGENT
}

/// The ids and names of the tool calls in `line`.
pub fn calls(agent: &str, line: &str) -> Vec<(String, String)> {
    if !reads(agent) || !line.contains("\"tool_use\"") {
        return Vec::new();
    }
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    blocks(&record)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|block| Some((block.get("id")?.as_str()?.to_owned(), block.get("name")?.as_str()?.to_owned())))
        .collect()
}

/// The calls whose results in `line` carry an image, by id.
pub fn imaged_results(agent: &str, line: &str) -> Vec<String> {
    if !reads(agent) || !line.contains("\"tool_result\"") || !line.contains("\"base64\"") {
        return Vec::new();
    }
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    blocks(&record)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter(|block| {
            block.get("content").and_then(Value::as_array).is_some_and(|parts| parts.iter().any(|part| base64(part).is_some()))
        })
        .filter_map(|block| block.get("tool_use_id")?.as_str().map(str::to_owned))
        .collect()
}

/// `line` with each image in the results of the calls `computer` names
/// replaced by the stub `keep` answers, or `None` when it has none. An
/// image `keep` answers `None` for stays. The same image elsewhere in the
/// line, as Claude Code repeats a result beside its message, goes too.
pub fn stub(
    agent: &str,
    line: &str,
    computer: impl Fn(&str) -> bool,
    mut keep: impl FnMut(Found<'_>) -> Option<Kept>,
) -> Option<String> {
    if imaged_results(agent, line).iter().all(|id| !computer(id)) {
        return None;
    }
    let mut record = serde_json::from_str::<Value>(line).ok()?;
    let mut shots: Vec<(String, Kept)> = Vec::new();
    for block in blocks(&record) {
        let ours = block.get("type").and_then(Value::as_str) == Some("tool_result")
            && block.get("tool_use_id").and_then(Value::as_str).is_some_and(&computer);
        for part in block.get("content").and_then(Value::as_array).into_iter().flatten().filter(|_| ours) {
            let Some(found) = base64(part) else { continue };
            if shots.iter().any(|(data, _)| data == found.data) {
                continue;
            }
            if let Some(kept) = keep(found) {
                shots.push((found.data.to_owned(), kept));
            }
        }
    }
    if shots.is_empty() {
        return None;
    }
    replace_images(&mut record, &mut |part| {
        let found = base64(part)?;
        let (_, kept) = shots.iter().find(|(data, _)| data == found.data)?;
        Some(stub_block(kept))
    });
    Some(record.to_string())
}

/// The stubs `line` carries.
pub fn stubs(line: &str) -> Vec<Kept> {
    if !line.contains(SOURCE) {
        return Vec::new();
    }
    let Ok(mut record) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    replace_images(&mut record, &mut |part| {
        if let Some(kept) = kept(part) {
            found.push(kept);
        }
        None
    });
    let mut seen = HashSet::new();
    found.retain(|kept| seen.insert(kept.blob.clone()));
    found
}

/// `line` as an agent reads it back: each stub the screenshot again where
/// `have` has its bytes, as base64, else a text placeholder. `None` when
/// it has no stubs.
pub fn unstub(line: &str, mut have: impl FnMut(&Kept) -> Option<String>) -> Option<String> {
    if !line.contains(SOURCE) {
        return None;
    }
    let mut record = serde_json::from_str::<Value>(line).ok()?;
    let mut any = false;
    replace_images(&mut record, &mut |part| {
        let kept = kept(part)?;
        any = true;
        Some(match have(&kept) {
            Some(data) => json!({"type": "image", "source": {"type": "base64", "media_type": kept.media_type, "data": data}}),
            None => json!({"type": "text", "text": kept.placeholder()}),
        })
    });
    any.then(|| record.to_string())
}

/// A stub image block's stub.
pub fn kept(block: &Value) -> Option<Kept> {
    let source = block.get("source")?;
    (block.get("type")?.as_str()? == "image" && source.get("type")?.as_str()? == SOURCE).then_some(())?;
    serde_json::from_value(source.clone()).ok()
}

fn stub_block(kept: &Kept) -> Value {
    let mut source = serde_json::to_value(kept).expect("a stub serializes");
    if let Value::Object(source) = &mut source {
        source.insert("type".into(), SOURCE.into());
    }
    json!({"type": "image", "source": source})
}

/// The message's content blocks.
fn blocks(record: &Value) -> impl Iterator<Item = &Map<String, Value>> {
    record.pointer("/message/content").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object)
}

fn base64(part: &Value) -> Option<Found<'_>> {
    let source = part.get("source")?;
    (part.get("type")?.as_str()? == "image" && source.get("type")?.as_str()? == "base64").then_some(())?;
    Some(Found { media_type: source.get("media_type")?.as_str()?, data: source.get("data")?.as_str()? })
}

/// Replaces every value in `value` that `with` answers for, looking inside
/// only those it doesn't.
fn replace_images(value: &mut Value, with: &mut impl FnMut(&Value) -> Option<Value>) {
    if let Some(replaced) = with(value) {
        *value = replaced;
        return;
    }
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| replace_images(item, with)),
        Value::Object(fields) => fields.values_mut().for_each(|field| replace_images(field, with)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = crate::claude::AGENT;

    fn call(id: &str, name: &str) -> String {
        json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": name, "input": {}}]}})
            .to_string()
    }

    fn result(id: &str, data: &str) -> String {
        let image = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}});
        json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": [{"type": "text", "text": "ok"}, image]}]},
            "toolUseResult": [{"type": "text", "text": "ok"}, image],
        })
        .to_string()
    }

    fn kept(data: &str) -> Kept {
        Kept {
            media_type: "image/png".into(),
            blob: format!("{:0>64}", data.len()),
            size: data.len() as u64,
            width: Some(1280),
            height: Some(800),
            machine: "laptop-7".into(),
        }
    }

    #[test]
    fn computer_tools_by_name() {
        assert!(is_computer_tool("mcp__computer__screenshot"));
        assert!(is_computer_tool("mcp__computer-use__left_click"));
        assert!(!is_computer_tool("mcp__silt__silt_show"));
        assert!(!is_computer_tool("Read"));
        assert!(!is_computer_tool("mcp__computer__"));
        assert_eq!(calls(AGENT, &call("t1", "mcp__computer__zoom")), [("t1".to_owned(), "mcp__computer__zoom".to_owned())]);
    }

    #[test]
    fn only_a_computer_calls_screenshot_becomes_a_stub_everywhere_in_its_line() {
        let line = result("t1", "iVBORw0KGgo");
        assert_eq!(imaged_results(AGENT, &line), ["t1"]);
        assert_eq!(stub(AGENT, &line, |_| false, |_| unreachable!()), None, "a Read of a PNG stays");

        let stubbed = stub(
            AGENT,
            &line,
            |id| id == "t1",
            |found| {
                assert_eq!(found, Found { media_type: "image/png", data: "iVBORw0KGgo" });
                Some(kept(found.data))
            },
        )
        .expect("stubbed");
        assert!(!stubbed.contains("iVBORw0KGgo"), "neither copy is left: {stubbed}");
        assert_eq!(stubs(&stubbed), [kept("iVBORw0KGgo")]);
        assert!(stubbed.contains("\"ok\""), "the words stay");
    }

    #[test]
    fn a_stub_reads_back_as_the_image_here_and_as_words_elsewhere() {
        let line = result("t1", "iVBORw0KGgo");
        let stubbed = stub(AGENT, &line, |_| true, |found| Some(kept(found.data))).expect("stubbed");

        let here = unstub(&stubbed, |_| Some("iVBORw0KGgo".into())).expect("has stubs");
        assert_eq!(serde_json::from_str::<Value>(&here).unwrap(), serde_json::from_str::<Value>(&line).unwrap());

        let elsewhere = unstub(&stubbed, |_| None).expect("has stubs");
        assert!(elsewhere.contains("kept on laptop-7"), "{elsewhere}");
        assert!(!elsewhere.contains(SOURCE), "no agent reads a stub: {elsewhere}");
        assert_eq!(unstub(&line, |_| None), None);
    }

    #[test]
    fn a_stub_reads_as_an_image_kept_on_its_machine() {
        let stubbed = stub(AGENT, &result("t1", "iVBORw0KGgo"), |_| true, |found| Some(kept(found.data))).expect("stubbed");
        let read = crate::reader(AGENT).push(&stubbed);
        let stored = read
            .entries
            .into_iter()
            .find_map(|entry| match entry {
                crate::Entry::Image { media_type, data, stored } => {
                    assert_eq!((media_type.as_str(), data.as_str()), ("image/png", ""));
                    stored
                }
                _ => None,
            })
            .expect("an image");
        assert_eq!(stored.kept_on.as_deref(), Some("laptop-7"));
        assert_eq!((stored.width, stored.height, stored.size), (Some(1280), Some(800), 11));
    }

    #[test]
    fn a_screenshot_kept_nowhere_stays() {
        let line = result("t1", "iVBORw0KGgo");
        assert_eq!(stub(AGENT, &line, |_| true, |_| None), None);
    }

    #[test]
    fn other_agents_are_left_alone() {
        assert!(imaged_results("codex", &result("t1", "iVBORw0KGgo")).is_empty());
    }
}
