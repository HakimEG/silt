//! What a tool gives back: text and images, as MCP content blocks.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

/// Most bytes of text one tool answer carries.
pub const MAX_OUTPUT: usize = 64 * 1024;
/// Most bytes of one image, base64-encoded as it is sent. Images are kept
/// out of [`MAX_OUTPUT`]: a screenshot can't be cut and still be read, and
/// the providers' own limit per image is 5 MB.
pub const MAX_IMAGE: usize = 5 * 1024 * 1024;

/// A tool's answer: content blocks, in the order the agent reads them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Answer(Vec<Content>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Image(Image),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub kind: ImageKind,
    pub bytes: Vec<u8>,
}

/// The image formats every agent CLI that shows MCP images takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl ImageKind {
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }
}

impl Answer {
    pub fn text(text: impl Into<String>) -> Self {
        Self(vec![Content::Text(text.into())])
    }

    #[must_use]
    pub fn and_text(mut self, text: impl Into<String>) -> Self {
        self.0.push(Content::Text(text.into()));
        self
    }

    #[must_use]
    pub fn and_image(mut self, kind: ImageKind, bytes: Vec<u8>) -> Self {
        self.0.push(Content::Image(Image { kind, bytes }));
        self
    }

    pub fn blocks(&self) -> &[Content] {
        &self.0
    }

    /// The MCP `content` array: text cut to [`MAX_OUTPUT`] in all, or an
    /// error naming the image over [`MAX_IMAGE`].
    pub(crate) fn content(self) -> Result<Value, String> {
        let mut budget = MAX_OUTPUT;
        let mut cut = false;
        let mut blocks = Vec::with_capacity(self.0.len());
        for block in self.0 {
            match block {
                Content::Text(_) if cut => {}
                Content::Text(text) if text.len() <= budget => {
                    budget -= text.len();
                    blocks.push(json!({"type": "text", "text": text}));
                }
                Content::Text(text) => {
                    cut = true;
                    blocks.push(json!({"type": "text", "text": clip(&text, budget)}));
                }
                Content::Image(Image { kind, bytes }) => {
                    let encoded = base64::encoded_len(bytes.len(), true).unwrap_or(usize::MAX);
                    if encoded > MAX_IMAGE {
                        return Err(format!(
                            "an image of {encoded} bytes, encoded, is over the {MAX_IMAGE}-byte cap for one image; \
                             ask for a smaller one, such as a region or a lower scale"
                        ));
                    }
                    blocks.push(json!({"type": "image", "data": STANDARD.encode(bytes), "mimeType": kind.mime_type()}));
                }
            }
        }
        Ok(Value::Array(blocks))
    }
}

impl From<String> for Answer {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

impl From<&str> for Answer {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

/// A tool's text, clipped so one answer can't fill the agent's context.
pub(crate) fn bounded(text: String) -> String {
    if text.len() <= MAX_OUTPUT { text } else { clip(&text, MAX_OUTPUT) }
}

fn clip(text: &str, budget: usize) -> String {
    let mut end = budget.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (cut at {MAX_OUTPUT} bytes; ask for less, such as a smaller limit)", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_round_trips() {
        let png = vec![0x89, b'P', b'N', b'G', 0, 1, 2, 3];
        let content = Answer::text("before").and_image(ImageKind::Png, png.clone()).and_text("after").content().expect("fits");
        assert_eq!(content[0], json!({"type": "text", "text": "before"}));
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/png");
        let data = content[1]["data"].as_str().expect("base64");
        assert_eq!(STANDARD.decode(data).expect("decodes"), png);
        assert_eq!(content[2], json!({"type": "text", "text": "after"}));
    }

    #[test]
    fn text_is_cut_across_blocks_but_images_are_not() {
        let half = "a".repeat(MAX_OUTPUT / 2 + 1);
        let content = Answer::text(half.clone())
            .and_image(ImageKind::Jpeg, vec![7; 1024])
            .and_text(half.clone())
            .and_text("dropped")
            .content()
            .expect("fits");
        assert_eq!(content.as_array().map(Vec::len), Some(3), "the text after the cut is dropped");
        assert_eq!(content[1]["mimeType"], "image/jpeg");
        let second = content[2]["text"].as_str().expect("text");
        assert!(second.contains("cut at"));
        assert!(half.len() + second.len() < MAX_OUTPUT + 100);
    }

    #[test]
    fn an_image_over_the_cap_is_refused() {
        let error = Answer::default().and_image(ImageKind::Png, vec![0; MAX_IMAGE]).content().expect_err("too big");
        assert!(error.contains("over the") && error.contains("smaller"), "{error}");
        let largest = MAX_IMAGE / 4 * 3;
        assert!(Answer::default().and_image(ImageKind::Png, vec![0; largest]).content().is_ok());
    }

    #[test]
    fn text_cuts_on_a_char_boundary() {
        assert!(bounded("é".repeat(MAX_OUTPUT)).len() < MAX_OUTPUT + 100);
    }
}
