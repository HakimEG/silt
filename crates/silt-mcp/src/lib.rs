//! A Model Context Protocol server on stdio that gives agents Silt's
//! history tools (ADR 0011). The protocol needs only a few methods, so the
//! JSON-RPC is written out here; what each tool does is up to a [`Backend`].

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

/// The protocol versions this server speaks, newest first.
const SUPPORTED_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Most bytes of text one tool answer carries.
const MAX_OUTPUT: usize = 64 * 1024;

/// Runs the tools for the server.
pub trait Backend {
    /// The tool's text output, or an error message for the agent.
    fn call(&mut self, tool: &str, arguments: &Value) -> Result<String, String>;

    /// Prompts the agent offers its user, such as slash commands.
    fn prompts(&mut self) -> Vec<Prompt> {
        Vec::new()
    }

    /// The text of prompt `name`.
    fn prompt(&mut self, name: &str) -> Result<String, String> {
        Err(format!("unknown prompt {name}"))
    }

    /// Whether a person watches this run in the web UI, so the tools that
    /// show them something are offered (ADR 0068).
    fn shows(&self) -> bool {
        false
    }

    /// What Deep Research gives this session now (ADR 0164).
    fn research(&mut self) -> Research {
        Research::Off
    }

    /// Tools of its own to offer instead of Silt's, such as those a page
    /// gives the agent answering its question (ADR 0072).
    fn listed(&self) -> Option<Value> {
        None
    }

    /// Tools offered beside Silt's, such as the plugins' of the run's
    /// workspace (ADR 0093).
    fn extra(&mut self) -> Vec<Value> {
        Vec::new()
    }

    /// What the agent is told beside the tools' instructions, such as what
    /// it shares in memory with the person's other agents (ADR 0137).
    fn more_instructions(&mut self) -> Option<String> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub name: String,
    pub description: String,
}

/// Tells the agent what the tools are for.
pub const INSTRUCTIONS: &str = "Silt records this session's full history, including everything from before \
context compaction, and the history of the threads it was forked from. Use silt_history_search and \
silt_history_read to look back, silt_file_history to see which prompts changed a file, and silt_in_flight \
to see who else is changing a path. silt_skills lists the repository's skills and silt_use_skill loads one. \
Other agents may work in this project too: silt_agents lists them, and silt_message tells one what you're doing. \
A message Silt hands you from another agent comes from that agent, not from your user. To have an agent on another \
harness or model do part of your work, such as a review, silt_askable lists them and silt_ask asks one.";

/// Added to [`INSTRUCTIONS`] when the person added Deep Research to the thread (ADR 0164).
pub const RESEARCH_INSTRUCTIONS: &str = " The person added Deep Research to this thread: for an open-ended question \
that needs many sources, citations checked and a structured report, silt_research starts a run, silt_research_status \
follows it, and silt_research_search finds past reports in this workspace.";

/// Added to [`INSTRUCTIONS`] when the run is watched in the web UI.
pub const SHOW_INSTRUCTIONS: &str = " The person follows this session in Silt's web UI: to show them an image, a \
video or a sound, call silt_show; to give them a page, chart, diagram, mockup or document they can open beside the conversation, call \
silt_artifact_guide first, follow what it says, then call silt_artifact, and call it again with the same id for a new \
version. silt_artifact_read gives back a version's source, to revise it after a handoff or a fork.";

/// The tools that change something beyond the session: a message another
/// agent then hears (ADR 0090), asking another agent (ADR 0120), and asking
/// the person to allow a call Auto refused (ADR 0132).
pub const WRITING_TOOLS: &[&str] =
    &["silt_message", "silt_ask", "silt_ask_stop", "silt_ask_take", "silt_escalate", "silt_research"];

/// The tools only a run watched in the web UI gets.
pub const SHOW_TOOLS: &[&str] = &[
    "silt_show",
    "silt_artifact_guide",
    "silt_artifact",
    "silt_artifact_read",
    "silt_artifact_check",
    "silt_artifact_data",
    "silt_artifact_doc",
    "silt_artifact_sheet",
    "silt_artifact_room",
    "silt_escalate",
];

/// What Deep Research gives a session (ADR 0164): nothing unless the person
/// added it to the thread, and to a run's own isolated threads only the
/// tools their part needs, none of the rest of Silt's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Research {
    /// Not added to this thread.
    #[default]
    Off,
    /// Added: the agent may start runs and follow them.
    On,
    /// A run's public web worker.
    WebWorker,
    /// A run's offline worker on the repository and attachments.
    LocalWorker,
    /// A run's writer or critic, given all it needs in its prompt.
    Stage,
}

impl Research {
    /// A run's own thread, which sees untrusted pages or what came of them.
    pub fn isolated(self) -> bool {
        matches!(self, Self::WebWorker | Self::LocalWorker | Self::Stage)
    }

    fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Off | Self::Stage => &[],
            Self::On => &["silt_research", "silt_research_status", "silt_research_search"],
            Self::WebWorker => &["silt_research_fetch", "silt_research_read_source", "silt_research_note"],
            Self::LocalWorker => &["silt_research_note"],
        }
    }
}

/// The Deep Research tools' names.
pub const RESEARCH_TOOLS: &[&str] = &[
    "silt_research",
    "silt_research_status",
    "silt_research_search",
    "silt_research_fetch",
    "silt_research_read_source",
    "silt_research_note",
];

/// What the server says it's for, with the showing tools when offered.
pub fn instructions(shows: bool, research: Research) -> String {
    match research {
        Research::WebWorker => "You are an isolated Deep Research worker on the public web. Silt's tools here are \
silt_research_fetch, silt_research_read_source and silt_research_note; nothing of the person's workspace is reachable."
            .to_owned(),
        Research::LocalWorker => "You are an isolated, offline Deep Research worker on local files. Silt's tool here is \
silt_research_note."
            .to_owned(),
        Research::Stage => "You are an isolated Deep Research stage. Everything you need is in your prompt.".to_owned(),
        Research::Off | Research::On => {
            let research = if research == Research::On { RESEARCH_INSTRUCTIONS } else { "" };
            let shown = if shows { SHOW_INSTRUCTIONS } else { "" };
            format!("{INSTRUCTIONS}{research}{shown}")
        }
    }
}

/// The tools' names, descriptions and input schemas; `shows` adds the tools
/// that show the person something.
pub fn tools(shows: bool) -> Value {
    let mut tools = history_tools();
    if shows && let Some(list) = tools.as_array_mut() {
        list.extend(show_tools());
    }
    tools
}

fn show_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "silt_escalate",
            "description": "Ask the person to allow a call Silt's Auto check refused, when it's needed for what they asked. Name the call exactly as the refusal named it, and say why it's needed; they see both with Auto's reason, and answer. Allowed, the same call goes through once when you make it again. This waits up to 50 seconds; after that their answer comes to you later as a message from Silt.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "call": {"type": "string", "description": "The refused call, exactly as Silt's refusal named it"},
                    "why": {"type": "string", "description": "Why it's needed for what the person asked, in a sentence or two"}
                },
                "required": ["call", "why"]
            },
            "annotations": {"readOnlyHint": false}
        }),
        json!({
            "name": "silt_show",
            "description": "Show the person an image (PNG, JPEG, GIF, WebP or SVG), a video (MP4, MOV, WebM or Matroska) or a sound (MP3, WAV, Ogg (Vorbis or Opus), FLAC, M4A, AAC or WebM) in the conversation, such as a screenshot, a chart you rendered, a screen recording of a bug or speech you generated. A sound plays in the conversation with its waveform. Write the file first, then pass its path. There is no size limit; for a video, H.264 MP4 or WebM plays in every browser, and for a sound, MP3, WAV or M4A does.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The image, video or sound file, absolute or relative to the working directory"},
                    "caption": {"type": "string", "description": "A few words under it"}
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "silt_artifact_guide",
            "description": "Read before making an artifact: how to design it for Silt's frame, the design system that applies (its rules and token names), and the others there are. Call it once per artifact, before writing its first version.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["html", "svg", "markdown", "mermaid", "image", "video", "audio", "slides", "canvas", "data", "report", "doc", "sheet", "whiteboard"], "description": "What the artifact will be: video an MP4, MOV, WebM or Matroska file, audio an MP3, WAV, Ogg, FLAC, M4A, AAC or WebM file, slides a deck, canvas boards of mockups, data a page of numbers with their sources, report a structured citation-verified research report, doc a document people edit with you, sheet a grid with formulas, whiteboard notes and arrows people arrange together live"},
                    "design_system": {"type": "string", "description": "A design system to read instead of the one that applies, by the name the guide lists"}
                },
                "required": ["kind"]
            }
        }),
        json!({
            "name": "silt_artifact_check",
            "description": "Render a version of an HTML artifact as the person's panel shows it, at a phone's width and a desktop's, in light and dark, with a headless browser where Node and Playwright are installed: says what was blocked, what failed and whether it's too wide, and where each screenshot is. Use it once before telling the person, not in a loop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The artifact's id"},
                    "version": {"type": "integer", "description": "A version other than the latest"}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "silt_artifact_read",
            "description": "Read back a version of one of this thread's artifacts, the latest by default, to revise it: its source is written to a file outside the checkout, whose path this returns, and a short source is also returned whole. With asset, it reads a file someone added to the page instead, such as a photo or a CSV, the same way.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The artifact's id, as silt_artifact returned it or its card shows it"},
                    "version": {"type": "integer", "description": "A version other than the latest"},
                    "asset": {"type": "string", "description": "Instead, a file someone added to the page, by the id its page data names it with (_assets/<id>)"}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "silt_artifact_data",
            "description": "Read or write an artifact's page data, which its page reaches with silt.use(\"db\") (ADR 0072): seed a tracker or a poll after the first version, or read back what people entered. The artifact must declare db in its capabilities. Paths are collection/doc, collection/doc/collection/doc and so on; values are JSON.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The artifact's id"},
                    "op": {"type": "string", "enum": ["get", "list", "query", "set", "update", "delete", "batch", "str_replace", "add_asset"], "description": "What to do; add_asset adds a file of the checkout to the page's assets, as its people add them, and answers its id"},
                    "path": {"type": "string", "description": "A document's path, for get, set, update, delete and str_replace; for add_asset, a PNG, JPEG, GIF, WebP, SVG or PDF in the checkout, such as docs/diagram.png"},
                    "field": {"type": "string", "description": "For str_replace: the document's text field to edit"},
                    "old": {"type": "string", "description": "For str_replace: text that occurs once in the field"},
                    "new": {"type": "string", "description": "For str_replace: what replaces it"},
                    "collection": {"type": "string", "description": "A collection's path, for list and query"},
                    "value": {"description": "The document, for set"},
                    "fields": {"type": "object", "description": "Fields to merge in, for update; a null field removes it"},
                    "query": {"type": "object", "description": "For query: where (a list of {field, op, value}), order_by, descending, limit"},
                    "writes": {"type": "array", "items": {"type": "object"}, "description": "For batch: each {op: set|update|delete, path, value|fields}, all or none"},
                    "as_level": {"type": "string", "enum": ["read", "comment", "collaborator"], "description": "For get, list and query: read as another person at this level, to check that the rules hide from them what they should; writes refuse it"}
                },
                "required": ["id", "op"]
            }
        }),
        json!({
            "name": "silt_artifact_room",
            "description": "Speak in, or listen to, the room of a page that declares room (ADR 0081): the people viewing it right now, on every machine when the thread syncs with a server. Emit a moment to a topic, and read the last 100 moments and who's present. Nothing in a room is kept; lasting changes go in page data or a new version.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The artifact's id"},
                    "topic": {"type": "string", "description": "A topic to emit to, with data"},
                    "data": {"description": "What to emit, JSON"},
                    "presence": {"type": "object", "description": "Your presence, as a view's: what you're on, such as {\"status\": \"rewriting the risks\", \"item\": \"risk\"}, which the page's onPeers shows beside the people; it lapses 15 s after you last said anything"}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "silt_artifact_doc",
            "description": "Read or edit a doc artifact's text, which people may be editing at the same moment (ADR 0077): each edit merges with theirs. Make the doc first with silt_artifact, kind doc and Markdown content; then change it here, not by a new version. Each edit's old text must occur exactly once in the doc as it is now; read it first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The doc's id"},
                    "edits": {"type": "array", "description": "Changes in order, all or none; leave out to read the text", "items": {
                        "type": "object", "properties": {"old": {"type": "string"}, "new": {"type": "string"}}, "required": ["old", "new"]
                    }}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "silt_artifact_sheet",
            "description": "Read or write a sheet artifact's cells (ADR 0077). Make the sheet first with silt_artifact, kind sheet and content {\"rows\": [[...], ...]}, or {\"sheets\": [{\"rows\": ...}, ...]} for several; then write cells here by address; a formula reads another sheet as Sheet2!B3, with formulas such as =SUM(B2:B9). Rows and columns grow to fit. Formulas: SUM, AVERAGE, MIN, MAX, COUNT, COUNTA, IF, IFS, AND, OR, NOT, ROUND, ABS, CONCAT, TEXT, LEFT, RIGHT, LEN, TODAY, DATE, VLOOKUP, XLOOKUP, SUMIF, COUNTIF.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The sheet's id"},
                    "set": {"type": "object", "description": "Cells to write, such as {\"A1\": \"Task\", \"B7\": \"=SUM(B2:B6)\"}; \"\" clears one"},
                    "read": {"type": "string", "description": "A range whose computed values to read, such as A1:D20; leave both out to read the whole sheet"},
                    "sheet": {"type": "integer", "minimum": 1, "maximum": 16, "description": "Which sheet, from 1; the first when left out. Writing to the one after the last adds it"},
                    "insert": {"type": "object", "description": "Rows or columns put in before one, cells and formulas below or right moving with them: {\"rows\": 4, \"count\": 2} before row 4, or {\"columns\": \"C\"}. Done before set"},
                    "remove": {"type": "object", "description": "Rows or columns taken out, cells and all, from one: {\"rows\": 4, \"count\": 2} or {\"columns\": \"C\"}; a formula naming them shows #REF!. Ask the person first"},
                    "format": {"type": "object", "description": "The sheet's name and its columns' widths and number formats, such as {\"name\": \"Budget\", \"columns\": {\"B\": {\"width\": 120, \"format\": \"$#,##0.00\"}, \"C\": {\"format\": \"0%\"}}, \"cells\": {\"B7\": \"0.0%\"}}, a cell's own format going before its column's. Formats: 0, 0.0, #,##0, #,##0.00, 0%, 0.0%, those after $, €, £ or ¥, and dates' yyyy-mm-dd, d mmm yyyy, mmm yyyy, dd/mm/yyyy, mm/dd/yyyy; null or \"\" clears one. Formulas still name sheets by number, Sheet2!B3"}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "silt_artifact",
            "description": "Give the person a page, chart, diagram or document that opens beside the conversation, versioned. Without id it makes a new artifact (give title and kind) and returns its id; with the id of one you made, it adds a version, from new content or from edits to the last one. HTML runs sandboxed: scripts load only from cdnjs.cloudflare.com, cdn.jsdelivr.net/npm/, unpkg.com, cdn.tailwindcss.com and code.jquery.com, pinned to an exact version, and stylesheets only from Google Fonts; nothing else loads and nothing connects, so inline other styles, images and data. Call silt_artifact_guide before the first version.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "A short name, such as \"Rescan benchmark\""},
                    "kind": {"type": "string", "enum": ["html", "svg", "markdown", "mermaid", "image", "video", "audio", "slides", "canvas", "data", "report", "doc", "sheet", "whiteboard"], "description": "What the content is; an image, a video or a sound (audio) comes from path, with no size limit; slides, canvas, data and report are JSON that silt_artifact_guide describes; doc (Markdown) and sheet ({\"rows\": [[...]]}) are edited in place afterwards with silt_artifact_doc and silt_artifact_sheet"},
                    "content": {"type": "string", "description": "The text of an html, svg, markdown or mermaid artifact; give this or path"},
                    "path": {"type": "string", "description": "A file holding the content, absolute or relative to the working directory; needed for an image, a video or a sound"},
                    "id": {"type": "string", "description": "The id silt_artifact returned, to add a version of that artifact; title and kind then default to its last version's"},
                    "edits": {
                        "type": "array",
                        "description": "With id, in place of content or path: changes to the latest version's source, applied in order, all or none; each old text must occur exactly once",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old": {"type": "string", "description": "Text copied exactly from the source"},
                                "new": {"type": "string", "description": "What replaces it; empty deletes it"},
                                "file": {"type": "string", "description": "One of the version's files to change, rather than the page"}
                            },
                            "required": ["old", "new"]
                        }
                    },
                    "patch": {"type": "array", "description": "With id, for slides, canvas or data: an RFC 6902 JSON Patch of the latest version's content, such as [{\"op\": \"add\", \"path\": \"/slides/-\", \"value\": {...}}]", "items": {"type": "object"}},
                    "files": {"type": "object", "description": "For an html page, a deck or a canvas: files beside it, by relative path such as data.json, css/site.css or images/chart.png, each {content}, {base64} or {path}, or null to remove one; a page fetches them relative to itself, and slides and boards name them in src or href. The last version's files are kept unless named"},
                    "note": {"type": "string", "description": "What this version changed, in a few words, shown in the version menu"},
                    "description": {"type": "string", "description": "One sentence on what the artifact is, shown on its card; kept for later versions"},
                    "capabilities": {"type": "object", "description": "What the html page may use through silt.use(name), as {name: config}: db, artifact, user, downloads, comments, sample and the others silt_artifact_guide lists. Leave it out to keep the last version's; {} clears them"},
                    "design_system": {"type": "string", "description": "The design system whose tokens an html artifact's frame gets, by name, or none; by default the last version's, else the one silt_artifact_guide says applies"},
                    "contract": {"type": "string", "description": "The runtime contract an html page is written for, as silt.version reads it; by default its last version's. Pass latest only when moving a page to the newest on purpose."}
                },
                "required": []
            }
        }),
    ]
}

fn history_tools() -> Value {
    let thread =
        json!({"type": "string", "description": "Thread id or its last 12 characters; defaults to this session's thread"});
    let page = |required: &[&str]| {
        json!({
            "type": "object",
            "properties": {
                "thread": thread,
                "offset": {"type": "integer", "minimum": 0, "description": "First entry to read; defaults to the start"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Entries to read; defaults to 40"}
            },
            "required": required
        })
    };
    let query = |extra: &str| {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": format!("Words to look for{extra}")},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50}
            },
            "required": ["query"]
        })
    };
    let mut tools = json!([
        {
            "name": "silt_history_search",
            "description": "Search this session's full history, including what was compacted away and what the thread inherited from the thread it was forked from. Returns entry numbers to read with silt_history_read.",
            "inputSchema": query(" in this thread's history")
        },
        {
            "name": "silt_history_read",
            "description": "Read numbered entries of this session's full history (user and assistant messages, tool calls and results, compaction summaries), including everything before compaction.",
            "inputSchema": page(&[])
        },
        {
            "name": "silt_file_history",
            "description": "Which prompts and tool calls changed a file in this thread, oldest first.",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string", "description": "Path relative to the repository root"}},
                "required": ["path"]
            }
        },
        {
            "name": "silt_thread_search",
            "description": "Search the conversations of every thread on this machine, yours and your team's.",
            "inputSchema": query(" in all threads")
        },
        {
            "name": "silt_fork_read",
            "description": "Read another thread's history, such as the thread this one was forked from or a fork of it.",
            "inputSchema": page(&["thread"])
        },
        {
            "name": "silt_skills",
            "description": "List the skills this repository and the user provide (from .silt/skills, .agents/skills and ~/.agents/skills), with what each is for.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "silt_use_skill",
            "description": "Load a skill's instructions, and where its files are, to follow it for the current task.",
            "inputSchema": {
                "type": "object",
                "properties": {"name": {"type": "string", "description": "The skill's name, as silt_skills lists it"}},
                "required": ["name"]
            }
        },
        {
            "name": "silt_in_flight",
            "description": "Other threads in this repository that are changing a file or directory, with their owners and when they last touched it.",
            "inputSchema": {
                "type": "object",
                "properties": {"path": {"type": "string", "description": "File or directory, relative to the working directory"}},
                "required": ["path"]
            }
        },
        {
            "name": "silt_agents",
            "description": "The other agents working in this project now: each one's thread, where it works (your working tree, its own checkout or another clone), what it was asked, its recent files, and whether it's working or waiting for its user.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "silt_message",
            "description": "Tell another agent working in this project something, such as which files you're about to change. It gets the message after its next tool call, or with its next prompt if it waits for its user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": "The other agent's thread id, as silt_agents lists it"},
                    "text": {"type": "string", "description": "The message, at most 4000 characters"}
                },
                "required": ["to", "text"]
            }
        },
        {
            "name": "silt_askable",
            "description": "The agents you may ask to do part of your work, on this machine and by this workspace's rules: each one's id, and the models and effort levels it offers.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "silt_ask",
            "description": "Ask another agent, on another harness or model, to do part of your work, such as reviewing your change or writing its tests. Use your own subagents for work your own model does well; ask another agent for a different model's view or strengths. It starts with only your prompt, not this conversation, so say everything it needs. It works in a thread of its own, in your working tree (checkout `here`, the default) or in a checkout of its own forked from yours with your uncommitted edits (`own`). Only its final message comes back: its report. This waits up to 50 seconds for it; after that, the report comes to you later by itself, or call silt_ask_wait. Asking counts as running a command.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "description": "The agent to ask, by its id as silt_askable lists it, or its name"},
                    "to": {"type": "string", "description": "An earlier ask's id, to follow up with the same agent in its thread, in place of agent"},
                    "prompt": {"type": "string", "description": "What to do, with everything it needs to know"},
                    "title": {"type": "string", "description": "A short title for the ask, shown to the person"},
                    "model": {"type": "string", "description": "A model it offers, as silt_askable lists them; its default when unset"},
                    "effort": {"type": "string", "description": "An effort level it offers; its default when unset"},
                    "mode": {"type": "string", "enum": ["review", "work"], "description": "review: it reports and changes no files; work: it may edit. review by default"},
                    "checkout": {"type": "string", "enum": ["here", "own"], "description": "here: your working tree, beside you; own: a checkout of its own, whose changes you take with silt_ask_take. here by default"},
                    "wait": {"type": "boolean", "description": "Wait up to 50 seconds for its report; true by default"}
                },
                "required": ["prompt"]
            }
        },
        {
            "name": "silt_ask_wait",
            "description": "Wait up to 50 seconds more for an ask's report, by the id silt_ask gave.",
            "inputSchema": {"type": "object", "properties": {"ask": {"type": "string"}}, "required": ["ask"]}
        },
        {
            "name": "silt_ask_stop",
            "description": "Stop an ask that is still running, by its id.",
            "inputSchema": {"type": "object", "properties": {"ask": {"type": "string"}}, "required": ["ask"]}
        },
        {
            "name": "silt_ask_take",
            "description": "Take the changes an ask made in its own checkout into yours, by its id, as a pull. Asks in your working tree need nothing taken.",
            "inputSchema": {"type": "object", "properties": {"ask": {"type": "string"}}, "required": ["ask"]}
        }
    ]);
    // Each only reads, which a client such as a page connector relies on
    // (ADR 0080), but a message to another agent.
    for tool in tools.as_array_mut().into_iter().flatten() {
        let reads = !WRITING_TOOLS.contains(&tool["name"].as_str().unwrap_or_default());
        tool["annotations"] = json!({"readOnlyHint": reads});
    }
    tools
}

/// The Deep Research tools `research` offers.
pub fn research_tools(research: Research) -> Vec<Value> {
    let offered = research.tools();
    every_research_tool().into_iter().filter(|tool| offered.contains(&tool["name"].as_str().unwrap_or_default())).collect()
}

fn every_research_tool() -> Vec<Value> {
    let mut tools = json!([
        {
            "name": "silt_research",
            "description": "Start a multi-agent Deep Research investigation in this workspace: Silt plans sub-questions, runs isolated parallel web and local/repo workers, compiles a structured report artifact, and verifies claims against cached sources. Waits up to 50 seconds; check progress later with silt_research_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": {"type": "string", "description": "The open-ended research question to investigate"},
                    "effort": {"type": "string", "enum": ["quick", "standard", "thorough"], "description": "Depth tier: quick, standard (default), or thorough"},
                    "sources": {"type": "array", "items": {"type": "string", "enum": ["web", "repo", "attachments", "past_reports", "plugins"]}, "description": "Optional source scopes to consult"},
                    "wait": {"type": "boolean", "description": "Wait up to 50 seconds for completion; true by default"}
                },
                "required": ["question"]
            }
        },
        {
            "name": "silt_research_status",
            "description": "Read the current stage, worker progress, source counts, and verification summary of a deep research run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Research run id; defaults to this thread's latest run"}
                }
            }
        },
        {
            "name": "silt_research_search",
            "description": "Search previously completed Deep Research report artifacts in this workspace to reuse verified findings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Keywords to search for across past reports"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 20, "description": "Maximum reports to return (default 8)"}
                },
                "required": ["query"]
            }
        },
        {
            "name": "silt_research_fetch",
            "description": "Cleanly fetch a public http(s) URL during a Deep Research run, convert HTML to clean Markdown, store a BLAKE3 snapshot in the Source Ledger, and return a stable source id (s1, s2, ...), excerpt, and reachability status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Public http:// or https:// URL to fetch"}
                },
                "required": ["url"]
            }
        },
        {
            "name": "silt_research_read_source",
            "description": "Read a chunk of a fetched source's cached Markdown from Silt's Source Ledger by source id (progressive disclosure).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source_id": {"type": "string", "description": "Source id from silt_research_fetch (e.g. s1)"},
                    "offset": {"type": "integer", "minimum": 0, "description": "Character offset to start reading from"},
                    "limit": {"type": "integer", "minimum": 256, "maximum": 32000, "description": "Characters to return (default 12000)"}
                },
                "required": ["source_id"]
            }
        },
        {
            "name": "silt_research_note",
            "description": "Record a distilled evidence finding with bound source ids and an optional verbatim quote in Silt's Source Ledger.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "finding": {"type": "string", "description": "Distilled factual finding"},
                    "source_ids": {"type": "array", "items": {"type": "string"}, "description": "Source ids (s1, s2) or repo:// paths supporting this finding"},
                    "quote": {"type": "string", "description": "Optional verbatim quote from the source supporting the finding"}
                },
                "required": ["finding"]
            }
        }
    ]);
    let mut tools = std::mem::take(tools.as_array_mut().expect("a list"));
    for tool in &mut tools {
        let reads = !WRITING_TOOLS.contains(&tool["name"].as_str().unwrap_or_default());
        tool["annotations"] = json!({"readOnlyHint": reads});
    }
    tools
}

/// Serves newline-delimited JSON-RPC from `input` until it ends. A line
/// that isn't UTF-8 gets an error reply like any other unreadable message.
pub fn serve(input: impl BufRead, mut output: impl Write, backend: &mut impl Backend) -> io::Result<()> {
    let mut session = Session::default();
    for line in input.split(b'\n') {
        let line = line?;
        let response = match std::str::from_utf8(&line) {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => respond(line, backend, &mut session),
            Err(_) => Some(error_response(&Value::Null, -32700, "parse error: the message is not UTF-8")),
        };
        let Some(response) = response else {
            continue;
        };
        writeln!(output, "{response}")?;
        if std::mem::take(&mut session.changed) {
            writeln!(output, "{}", json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}))?;
        }
        output.flush()?;
    }
    Ok(())
}

/// What one connection's client was last given.
#[derive(Default)]
struct Session {
    /// What Deep Research gave the tools last listed.
    listed: Option<Research>,
    /// The client should list the tools again.
    changed: bool,
}

/// The version to speak: the client's when it is one of these, else the
/// newest.
fn protocol_version(requested: Option<&str>) -> &'static str {
    SUPPORTED_PROTOCOLS.iter().copied().find(|version| Some(*version) == requested).unwrap_or(SUPPORTED_PROTOCOLS[0])
}

/// Checks that the session is offered `tool`, and a call's integer
/// arguments against the bounds its tool declares.
fn check_arguments(tool: &str, arguments: &Value, shows: bool, research: Research) -> Result<(), String> {
    let refused = (!shows && SHOW_TOOLS.contains(&tool))
        || (RESEARCH_TOOLS.contains(&tool) && !research.tools().contains(&tool))
        || (research.isolated() && tool.starts_with("silt_") && !research.tools().contains(&tool));
    if refused {
        return Err(format!("unknown tool {tool}"));
    }
    let mut tools = tools(shows);
    if let Some(list) = tools.as_array_mut() {
        list.extend(every_research_tool());
    }
    let Some(properties) = tools
        .as_array()
        .and_then(|tools| tools.iter().find(|candidate| candidate["name"] == tool))
        .and_then(|found| found.pointer("/inputSchema/properties"))
        .and_then(Value::as_object)
    else {
        return Ok(());
    };
    for (name, schema) in properties {
        let Some(value) = arguments.get(name).filter(|_| schema["type"] == "integer") else {
            continue;
        };
        let number = value.as_i64().ok_or_else(|| format!("{name} must be a whole number"))?;
        if let Some(minimum) = schema["minimum"].as_i64().filter(|minimum| number < *minimum) {
            return Err(format!("{name} must be at least {minimum}"));
        }
        if let Some(maximum) = schema["maximum"].as_i64().filter(|maximum| number > *maximum) {
            return Err(format!("{name} must be at most {maximum}"));
        }
    }
    Ok(())
}

/// A tool's text, clipped so one answer can't fill the agent's context.
fn bounded(text: String) -> String {
    if text.len() <= MAX_OUTPUT {
        return text;
    }
    let mut end = MAX_OUTPUT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (cut at {MAX_OUTPUT} bytes; ask for less, such as a smaller limit)", &text[..end])
}

/// The response to one message; `None` for notifications.
fn respond(line: &str, backend: &mut impl Backend, session: &mut Session) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => return Some(error_response(&Value::Null, -32700, &format!("parse error: {error}"))),
    };
    let id = message.get("id")?.clone();
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": protocol_version(params.get("protocolVersion").and_then(Value::as_str)),
            "capabilities": {"tools": {"listChanged": true}, "prompts": {}},
            "serverInfo": {"name": "silt", "version": env!("CARGO_PKG_VERSION")},
            "instructions": told(backend)
        }),
        "ping" => json!({}),
        "tools/list" => {
            let listed = backend.listed().unwrap_or_else(|| {
                let research = backend.research();
                session.listed = Some(research);
                let mut all = if research.isolated() { json!([]) } else { tools(backend.shows()) };
                if let Some(all) = all.as_array_mut() {
                    all.extend(research_tools(research));
                    all.extend(backend.extra());
                }
                all
            });
            json!({ "tools": listed })
        }
        "prompts/list" => {
            let prompts: Vec<Value> = backend
                .prompts()
                .into_iter()
                .map(|prompt| json!({"name": prompt.name, "description": prompt.description, "arguments": []}))
                .collect();
            json!({ "prompts": prompts })
        }
        "prompts/get" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            match backend.prompt(name) {
                Ok(text) => json!({"messages": [{"role": "user", "content": {"type": "text", "text": text}}]}),
                Err(message) => return Some(error_response(&id, -32602, &message)),
            }
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let listed = backend.listed();
            let research = if listed.is_none() { backend.research() } else { Research::Off };
            // Deep Research added to the thread, or taken off, since the client listed the tools.
            if session.listed.is_some_and(|before| before != research) {
                session.listed = Some(research);
                session.changed = true;
            }
            let checked = match listed {
                Some(listed) if listed.as_array().is_some_and(|listed| listed.iter().any(|tool| tool["name"] == name)) => Ok(()),
                Some(_) => Err(format!("unknown tool {name}")),
                None => check_arguments(name, &arguments, backend.shows(), research),
            };
            match checked.and_then(|()| backend.call(name, &arguments)) {
                Ok(text) => json!({"content": [{"type": "text", "text": bounded(text)}], "isError": false}),
                Err(text) => json!({"content": [{"type": "text", "text": bounded(text)}], "isError": true}),
            }
        }
        other => return Some(error_response(&id, -32601, &format!("unknown method {other}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// What the server tells the agent it's for; a run's isolated threads hear
/// nothing of the person's memory.
fn told(backend: &mut impl Backend) -> String {
    let research = backend.research();
    let told = instructions(backend.shows(), research);
    match backend.more_instructions().filter(|_| !research.isolated()) {
        Some(more) => format!("{told}\n\n{more}"),
        None => told,
    }
}

fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gemini refuses every tool of a session when one array's schema has no
    /// `items`, so Antigravity couldn't start with Silt's tools at all.
    #[test]
    fn every_array_in_a_tool_says_what_it_holds() {
        fn arrays_without_items(schema: &Value, at: String, found: &mut Vec<String>) {
            match schema {
                Value::Object(fields) => {
                    if fields.get("type") == Some(&json!("array")) && !fields.contains_key("items") {
                        found.push(at.clone());
                    }
                    for (name, value) in fields {
                        arrays_without_items(value, format!("{at}.{name}"), found);
                    }
                }
                Value::Array(values) => {
                    for (index, value) in values.iter().enumerate() {
                        arrays_without_items(value, format!("{at}[{index}]"), found);
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        for tool in tools(true).as_array().expect("a list").iter().chain(&every_research_tool()) {
            arrays_without_items(&tool["inputSchema"], tool["name"].as_str().expect("a name").to_owned(), &mut found);
        }
        assert!(found.is_empty(), "arrays without items: {found:?}");
    }

    #[test]
    fn every_tool_only_reads_but_messages_and_asks_to_other_agents() {
        let writing = ["silt_message", "silt_ask", "silt_ask_stop", "silt_ask_take", "silt_research"];
        for tool in tools(false).as_array().expect("a list").iter().chain(&every_research_tool()) {
            let name = tool["name"].as_str().expect("a name");
            assert_eq!(tool["annotations"]["readOnlyHint"], json!(!writing.contains(&name)), "{name}");
        }
        assert!(INSTRUCTIONS.contains("silt_agents") && INSTRUCTIONS.contains("not from your user"));
        assert!(INSTRUCTIONS.contains("silt_askable") && INSTRUCTIONS.contains("silt_ask "));
    }

    #[derive(Default)]
    struct Echo {
        shows: bool,
        /// What Deep Research gives the session at each call of `research`.
        research: Vec<Research>,
    }

    impl Backend for Echo {
        fn shows(&self) -> bool {
            self.shows
        }

        fn research(&mut self) -> Research {
            if self.research.len() > 1 { self.research.remove(0) } else { self.research.first().copied().unwrap_or_default() }
        }

        fn call(&mut self, tool: &str, arguments: &Value) -> Result<String, String> {
            match tool {
                "silt_history_search" => Ok(format!("searched {}", arguments["query"])),
                other => Err(format!("no {other}")),
            }
        }

        fn prompts(&mut self) -> Vec<Prompt> {
            vec![Prompt { name: "land".into(), description: "Land the branch".into() }]
        }

        fn prompt(&mut self, name: &str) -> Result<String, String> {
            (name == "land").then(|| "Land it.".to_owned()).ok_or_else(|| "no such prompt".to_owned())
        }
    }

    fn exchange(lines: &[&str]) -> Vec<Value> {
        exchange_with(lines, Echo::default())
    }

    fn exchange_with(lines: &[&str], mut backend: Echo) -> Vec<Value> {
        let mut output = Vec::new();
        serve(lines.join("\n").as_bytes(), &mut output, &mut backend).expect("serves");
        String::from_utf8(output).expect("utf-8").lines().map(|line| serde_json::from_str(line).expect("json")).collect()
    }

    #[test]
    fn answers_the_handshake_lists_tools_and_calls_them() {
        let replies = exchange(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"silt_history_search","arguments":{"query":"lexer"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/list"}"#,
        ]);
        assert_eq!(replies.len(), 5, "notifications get no reply");
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(
            replies[1]["result"]["tools"].as_array().map(Vec::len),
            Some(15),
            "the history tools, the peer tools and the ask tools"
        );
        assert_eq!(replies[2]["result"]["content"][0]["text"], "searched \"lexer\"");
        assert_eq!(replies[3]["result"]["isError"], true);
        assert_eq!(replies[4]["error"]["code"], -32601);
    }

    fn names(listed: &Value) -> Vec<String> {
        listed["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().expect("a name").to_owned())
            .collect()
    }

    #[test]
    fn research_tools_are_offered_only_where_research_was_added() {
        let list = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"silt_research","arguments":{"question":"x"}}}"#,
        ];
        let off = exchange(&list);
        assert!(!names(&off[1]).iter().any(|name| name.starts_with("silt_research")));
        assert!(!off[0]["result"]["instructions"].as_str().unwrap_or_default().contains("silt_research"));
        assert_eq!(off[2]["result"]["content"][0]["text"], "unknown tool silt_research");

        let on = exchange_with(&list, Echo { research: vec![Research::On], ..Echo::default() });
        let listed = names(&on[1]);
        assert!(["silt_research", "silt_research_status", "silt_research_search"].iter().all(|t| listed.iter().any(|n| n == t)));
        assert!(!listed.iter().any(|name| name == "silt_research_fetch"), "only a run's web workers fetch");
        assert!(on[0]["result"]["instructions"].as_str().unwrap_or_default().contains("silt_research"));
        assert_eq!(on[2]["result"]["content"][0]["text"], "no silt_research", "reaches the backend");
    }

    #[test]
    fn a_runs_isolated_threads_get_only_their_own_tools() {
        let lines = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"silt_history_search","arguments":{"query":"x"}}}"#,
        ];
        let web = exchange_with(&lines, Echo { shows: true, research: vec![Research::WebWorker] });
        assert_eq!(names(&web[1]), ["silt_research_fetch", "silt_research_read_source", "silt_research_note"]);
        assert!(!web[0]["result"]["instructions"].as_str().unwrap_or_default().contains("silt_history"));
        assert_eq!(web[2]["result"]["content"][0]["text"], "unknown tool silt_history_search");
        let local = exchange_with(&lines, Echo { research: vec![Research::LocalWorker], ..Echo::default() });
        assert_eq!(names(&local[1]), ["silt_research_note"]);
        let stage = exchange_with(&lines, Echo { research: vec![Research::Stage], ..Echo::default() });
        assert!(names(&stage[1]).is_empty());
    }

    #[test]
    fn the_client_hears_when_research_is_added_to_its_thread() {
        let replies = exchange_with(
            &[
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"silt_history_search","arguments":{"query":"x"}}}"#,
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            ],
            Echo { research: vec![Research::Off, Research::On], ..Echo::default() },
        );
        assert_eq!(replies[1]["result"]["isError"], false);
        assert_eq!(replies[2]["method"], "notifications/tools/list_changed");
        assert!(names(&replies[3]).iter().any(|name| name == "silt_research"));
    }

    #[test]
    fn holds_calls_to_their_declared_bounds() {
        let replies = exchange(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"silt_history_search","arguments":{"query":"x","limit":51}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"silt_history_read","arguments":{"limit":0}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"silt_history_search","arguments":{"query":"x","limit":50}}}"#,
        ]);
        assert_eq!(replies[0]["result"]["protocolVersion"], SUPPORTED_PROTOCOLS[0], "not a version it can't speak");
        assert_eq!(replies[1]["result"]["isError"], true);
        assert_eq!(replies[1]["result"]["content"][0]["text"], "limit must be at most 50");
        assert_eq!(replies[2]["result"]["content"][0]["text"], "limit must be at least 1");
        assert_eq!(replies[3]["result"]["isError"], false);
        assert!(bounded("é".repeat(MAX_OUTPUT)).len() < MAX_OUTPUT + 100);
    }

    #[test]
    fn a_line_that_isnt_utf8_is_answered_and_serving_goes_on() {
        let mut input = b"\xff\xfe\n".to_vec();
        input.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
        let mut output = Vec::new();
        serve(input.as_slice(), &mut output, &mut Echo::default()).expect("serves");
        let replies: Vec<Value> =
            String::from_utf8(output).expect("utf-8").lines().map(|line| serde_json::from_str(line).expect("json")).collect();
        assert_eq!(replies[0]["error"]["code"], -32700);
        assert_eq!(replies[1]["id"], 2);
    }

    #[test]
    fn the_showing_tools_are_offered_only_to_a_watched_run() {
        let lines = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"silt_show","arguments":{"path":"a.png"}}}"#,
        ];
        let names = |reply: &Value| -> Vec<String> {
            reply["result"]["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .map(|tool| tool["name"].as_str().unwrap_or_default().to_owned())
                .collect()
        };
        let quiet = exchange(&lines);
        assert!(!names(&quiet[1]).iter().any(|name| SHOW_TOOLS.contains(&name.as_str())));
        assert!(!quiet[0]["result"]["instructions"].as_str().unwrap_or_default().contains("silt_show"));
        assert_eq!(quiet[2]["result"]["content"][0]["text"], "unknown tool silt_show");

        let mut output = Vec::new();
        serve(lines.join("\n").as_bytes(), &mut output, &mut Echo { shows: true, ..Echo::default() }).expect("serves");
        let watched: Vec<Value> =
            String::from_utf8(output).expect("utf-8").lines().map(|line| serde_json::from_str(line).expect("json")).collect();
        assert!(SHOW_TOOLS.iter().all(|tool| names(&watched[1]).iter().any(|name| name == tool)));
        assert!(watched[0]["result"]["instructions"].as_str().unwrap_or_default().contains("silt_artifact"));
        assert_eq!(watched[2]["result"]["content"][0]["text"], "no silt_show", "the backend answers it");
    }

    #[test]
    fn offers_prompts() {
        let replies = exchange(&[
            r#"{"jsonrpc":"2.0","id":1,"method":"prompts/list"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"prompts/get","params":{"name":"land"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"prompts/get","params":{"name":"nope"}}"#,
        ]);
        assert_eq!(replies[0]["result"]["prompts"][0]["name"], "land");
        assert_eq!(replies[1]["result"]["messages"][0]["content"]["text"], "Land it.");
        assert_eq!(replies[2]["error"]["code"], -32602);
    }
}
