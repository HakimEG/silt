//! MCP's shapes for what the profiles build: tools to list and the results
//! of calling them.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use serde_json::Value;

use crate::image::Shot;

/// A tool as `tools/list` gives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

impl Tool {
    pub(crate) fn new(name: &str, description: &str, input_schema: Value) -> Self {
        Self { name: name.to_owned(), description: description.to_owned(), input_schema }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Content {
    Text {
        text: String,
    },
    Image {
        /// Base64.
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

impl Content {
    pub fn text(text: impl Into<String>) -> Self {
        Content::Text { text: text.into() }
    }

    pub fn png(shot: &Shot) -> Self {
        Content::Image { data: STANDARD.encode(&shot.png), mime_type: "image/png".to_owned() }
    }
}

/// A `tools/call` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolResult {
    pub content: Vec<Content>,
    #[serde(rename = "isError")]
    pub is_error: bool,
}

impl ToolResult {
    pub(crate) fn ok(content: Vec<Content>) -> Self {
        Self { content, is_error: false }
    }

    pub(crate) fn error(text: impl Into<String>) -> Self {
        Self { content: vec![Content::text(text)], is_error: true }
    }
}
