//! `ax`: the accessibility tree, offered by every profile. It answers with
//! the agnostic envelope whatever the profile, as no family has a native
//! format for it.

use serde_json::json;

use super::{AX_TOOL, Args, CallError, MAX_BATCH};
use crate::action::{Action, AxRef, AxVerb};
use crate::mcp::Tool;

pub(super) fn tool() -> Tool {
    Tool::new(
        AX_TOOL,
        "Read and act on the accessibility tree, which is often quicker and surer than pixels. mode observe lists the focused window's nodes, each with a ref such as r12; mode act runs up to 64 actions on those refs and answers with what each changed in the tree, new nodes getting new refs. Refs last until the next observe. Answers start with a JSON status line {ok, code, hint, completed, windows}.",
        json!({
            "type": "object",
            "properties": {
                "mode": {"type": "string", "enum": ["observe", "act"]},
                "actions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_BATCH,
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": {"type": "string", "enum": ["click", "focus", "set_value", "select", "expand", "collapse"]},
                            "ref": {"type": "string", "pattern": "^r[1-9][0-9]*$"},
                            "value": {"type": "string", "maxLength": 10000, "description": "The new text or value, for set_value."},
                        },
                        "required": ["type", "ref"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["mode"],
            "additionalProperties": false,
        }),
    )
}

pub(super) fn parse(args: &Args<'_>) -> Result<Vec<Action>, CallError> {
    match args.string("mode")? {
        "observe" => Ok(vec![Action::AxSnapshot]),
        "act" => args
            .items("actions", MAX_BATCH)?
            .iter()
            .map(|a| {
                let verb: AxVerb = serde_json::from_value(json!(a.string("type")?))
                    .map_err(|_| a.invalid("type", "isn't click, focus, set_value, select, expand or collapse"))?;
                let target: AxRef = a.string("ref")?.parse().map_err(|e| a.invalid("ref", e))?;
                let value = a.str("value")?.map(str::to_owned);
                if verb == AxVerb::SetValue && value.is_none() {
                    return Err(a.invalid("value", "is required for set_value"));
                }
                Ok(Action::AxAct { target, verb, value })
            })
            .collect(),
        other => Err(args.invalid("mode", format!("{other:?} isn't observe or act"))),
    }
}
