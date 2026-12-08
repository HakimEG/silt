//! What the web UI reads, as both a daemon and the hosting server answer it
//! (ADR 0011, ADR 0026), so the two can't drift apart.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use crate::theme::{
    AppearanceMode, AppearanceSettings, SeasonalSettings, SeasonalShow, ThemeCatalog, ThemeCheckView, ThemeColorView, ThemeCss,
    ThemeDetail, ThemeProblem, ThemeSaved, ThemeSource, ThemeSummary, ThemeSyntaxView,
};
use crate::{AgentState, Capabilities, InboxAction, Snooze, Startable, ThreadStatus, Visibility};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ThreadSummary {
    pub id: String,
    pub repo: String,
    pub title: Option<String>,
    /// The command of the agent that recorded its latest session.
    #[serde(default)]
    pub agent: Option<String>,
    pub created_ms: i64,
    pub messages: usize,
    pub edits: usize,
    /// Whether it records edits by other agents that worked in the same
    /// clone, which a diff can leave out (ADR 0089).
    #[serde(default)]
    pub shared: bool,
    /// `here` when checked out on this machine, `remote` when only known
    /// from the server, `moved` when another device took it over.
    pub location: String,
    pub forked_from: Option<String>,
    /// The owner's user name; empty when this machine isn't on a server.
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub collaborators: Vec<String>,
    /// Whether this machine's user may write into it (ADR 0014).
    #[serde(default)]
    pub writable: bool,
    /// How the agent the web UI last ran in it here stands (ADR 0022).
    #[serde(default)]
    pub agent_state: Option<AgentState>,
    /// Commands and subagents its agent left running, which go on after
    /// its turn ends.
    #[serde(default)]
    pub background: u32,
    /// When something last happened in it.
    #[serde(default)]
    pub last_ms: i64,
    /// A merge request from it was approved.
    #[serde(default)]
    pub merged: bool,
    /// A merge request into it waits for this person's review.
    #[serde(default)]
    pub review: bool,
    #[serde(default)]
    pub mine: Mine,
    /// Its own visibility; none when it follows its project's or org's.
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// The server it syncs with (ADR 0032); none without one.
    #[serde(default)]
    pub server: Option<String>,
    /// It stays on this machine only, by its project's choice.
    #[serde(default)]
    pub local_only: bool,
    /// The workspace it's in on this machine (ADR 0065); none from a server.
    #[serde(default)]
    pub workspace: Option<String>,
    /// The Claude Code cloud session it records, as claude.ai names it
    /// (ADR 0040). A fork doesn't inherit it.
    #[serde(default)]
    pub cloud: Option<String>,
    /// Which of the person's own machines holds it, by name, when it isn't
    /// the one answering: the device of its lease.
    #[serde(default)]
    pub machine: Option<String>,
    /// Its agent works in a terminal, which answers it, not this page
    /// (ADR 0026).
    #[serde(default)]
    pub terminal: bool,
    /// The settings the agent the web UI last ran in it here ran with, for
    /// it to start again with; none from a server.
    #[serde(default)]
    pub agent_settings: Option<KeptSettings>,
}

/// The settings a thread's agent ran with, such as its model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct KeptSettings {
    /// The agent, by its name.
    pub agent: String,
    /// Each setting's value, by its id.
    pub settings: std::collections::BTreeMap<String, String>,
}

/// The cloud session among a thread's own deltas.
pub fn cloud_session<'a>(own: impl IntoIterator<Item = &'a silt_log::Delta>) -> Option<String> {
    own.into_iter().find_map(|delta| match &delta.op {
        silt_log::Op::Conv(silt_log::ConvOp::CloudSession { id, .. }) => Some(id.to_string()),
        _ => None,
    })
}

/// What this person keeps about a thread for themselves (ADR 0024).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Mine {
    pub pinned: bool,
    pub snoozed_until: Option<i64>,
    /// When it was snoozed, so activity since can wake it.
    pub snoozed_at: Option<i64>,
    pub wake_on_activity: bool,
    pub settled: bool,
    /// When they last opened it.
    pub seen_ms: Option<i64>,
    /// The turn they reviewed its changes through.
    pub reviewed_turn: Option<u32>,
}

impl Mine {
    /// A person's [`crate::ThreadState`] as the web UI reads it.
    pub fn of(state: Option<&crate::ThreadState>) -> Self {
        let value = |field: Option<crate::Stamped<bool>>| field.is_some_and(|field| field.value);
        let stamped = state.and_then(|state| state.snooze);
        let snooze = stamped.map(|snooze| snooze.value);
        Self {
            pinned: value(state.and_then(|state| state.pinned)),
            snoozed_until: snooze.and_then(|snooze| snooze.until),
            snoozed_at: stamped.filter(|snooze| snooze.value.until.is_some()).map(|snooze| snooze.at_ms),
            wake_on_activity: snooze.is_some_and(|snooze| snooze.wake_on_activity),
            settled: value(state.and_then(|state| state.settled)),
            seen_ms: state.and_then(|state| state.seen_ms).map(|seen| seen.value),
            reviewed_turn: state.and_then(|state| state.reviewed_turn).map(|turn| turn.value),
        }
    }
}

/// A change to [`Mine`]: the fields it sets; `seen` marks the thread seen now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct StateChange {
    pub pinned: Option<bool>,
    pub snooze: Option<Snooze>,
    pub settled: Option<bool>,
    pub seen: bool,
    /// The turn the thread was reviewed through.
    pub reviewed_turn: Option<u32>,
}

impl StateChange {
    /// The change as a [`crate::ThreadState`] stamped `now`, to merge.
    pub fn stamped(&self, thread: silt_types::ThreadId, now: i64) -> crate::ThreadState {
        let at = |value| crate::Stamped { value, at_ms: now };
        crate::ThreadState {
            thread,
            pinned: self.pinned.map(at),
            snooze: self.snooze.map(|snooze| crate::Stamped { value: snooze, at_ms: now }),
            settled: self.settled.map(at),
            seen_ms: self.seen.then_some(crate::Stamped { value: now, at_ms: now }),
            reviewed_turn: self.reviewed_turn.map(|value| crate::Stamped { value, at_ms: now }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum ShowLine {
    Entry {
        kind: String,
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: String,
    },
    Edits {
        tool_use_id: Option<String>,
        files: Vec<FileEdit>,
        /// Set for edits that weren't this thread's agent's alone (ADR 0089).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        shared: Option<SharedEdits>,
    },
    Compaction {
        summary: Option<String>,
    },
    Turn {
        mark: String,
    },
    /// Where the history moves to another thread's part, or back.
    Segment {
        label: String,
    },
    /// A pull or a merge.
    Event {
        text: String,
    },
}

/// Edits in a clone other agents work in too (ADR 0089).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SharedEdits {
    /// Made by another thread's agent; else by one of `agents`, this
    /// thread's own among them.
    pub others: bool,
    /// Each agent with its session's first 8 characters, as `claude 1a2b3c4d`.
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileEdit {
    pub path: String,
    pub inserted: usize,
    pub deleted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SearchResult {
    pub thread: String,
    pub kind: String,
    pub snippet: String,
    /// Set when the server answered.
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub status: Option<ThreadStatus>,
    #[serde(default)]
    pub repo: Option<String>,
    /// When it was said.
    #[serde(default)]
    pub time_ms: Option<i64>,
    /// The thread's turn it was said in, when the thread is here.
    #[serde(default)]
    pub turn: Option<usize>,
    /// The agent compacted its context after it.
    #[serde(default)]
    pub before_compaction: bool,
    /// The doc or sheet whose text it's in.
    #[serde(default)]
    pub artifact: Option<String>,
}

/// Server search filters (ADR 0011); dates are milliseconds since the epoch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SearchFilters {
    pub repo: Option<String>,
    pub author: Option<String>,
    pub status: Option<ThreadStatus>,
    pub branch: Option<String>,
    pub file: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

impl SearchFilters {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DaemonStatus {
    /// The default server's URL, and this machine's device there.
    pub server: Option<String>,
    pub device: Option<String>,
    /// Every server this machine is signed in to, the default first (ADR 0032).
    #[serde(default)]
    pub servers: Vec<SignIn>,
    pub sync_error: Option<String>,
    pub threads: usize,
    /// Threads whose history here differs from the server's, so they no
    /// longer push.
    pub diverged: Vec<String>,
    /// Recovery forks made since the daemon started.
    #[serde(default)]
    pub recovered: Vec<String>,
    /// The daemon's own version, as the web UI's status bar shows it.
    #[serde(default)]
    pub version: String,
    /// The recovery forks behind `recovered`, by thread, for the web UI's
    /// reconcile page.
    #[serde(default)]
    pub recoveries: Vec<RecoveryView>,
}

/// A thread whose history here differed from its server's, and the
/// recovery thread its work here moved to (ADR 0009).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RecoveryView {
    /// The thread, now as the server has it.
    pub thread: String,
    /// The fork of it holding this machine's work.
    pub recovery: String,
    pub time_ms: i64,
}

/// This machine's sign-in to a server, without its token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SignIn {
    pub url: String,
    pub user: String,
    pub device: String,
    /// This device's name there.
    pub name: String,
    #[serde(default)]
    pub sync_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MrSummary {
    pub id: String,
    pub fork: String,
    pub target: String,
    pub title: String,
    pub summary: String,
    /// `open`, `approved` or `declined: <reason>`.
    pub status: String,
    pub opened_ms: i64,
    /// When it was approved or declined.
    #[serde(default)]
    pub decided_ms: Option<i64>,
    /// What to change before it's taken, while it's open (ADR 0025).
    #[serde(default)]
    pub changes_requested: Option<String>,
    /// The fork has moved on since changes were asked for.
    #[serde(default)]
    pub updated_since: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MrDetails {
    pub mr: MrSummary,
    /// The fork's changes since the merge base.
    pub diff: String,
    /// Places both the fork and the target changed since the merge base.
    pub conflicts: Vec<String>,
    /// The fork's conversation since it forked.
    pub conversation: Vec<ShowLine>,
    /// The files it changes, and whether this person has looked at each as
    /// it is now (ADR 0024).
    #[serde(default)]
    pub files: Vec<MrFile>,
    /// A walk-through for reviewers, and who wrote it (ADR 0025).
    #[serde(default)]
    pub guide: Option<MrGuide>,
    /// Files stored whole that both sides changed to different content:
    /// they can't be merged, so approving keeps the side the reviewer picks.
    #[serde(default)]
    pub binary_conflicts: Vec<BinaryConflict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct BinaryConflict {
    pub path: String,
    /// Each side's size in bytes, or none when its blob isn't on the
    /// machine that answered.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub fork_size: Option<u64>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub target_size: Option<u64>,
    /// The side the merge kept, once the request is merged.
    #[serde(default)]
    pub kept: Option<MrSide>,
    /// Neither side was read, being over the record limit (ADR 0146).
    #[serde(default)]
    pub unrecorded: bool,
}

/// Which side of a merge request a conflicting file keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum MrSide {
    Fork,
    Target,
}

impl std::str::FromStr for MrSide {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "fork" => Ok(Self::Fork),
            "target" => Ok(Self::Target),
            other => Err(format!("{other:?} is not a side; say fork or target")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MrGuide {
    pub text: String,
    pub by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MrFile {
    pub path: String,
    pub seen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HistoryEntry {
    pub index: usize,
    /// The thread the entry was recorded in.
    pub thread: String,
    /// `own`, `inherited` (before the fork) or `upstream` (brought in by a pull).
    pub origin: String,
    /// `user`, `wake` (the agent went on by itself), `notice` (what Silt
    /// itself told the agent, which opens a turn as a prompt does), `assistant`,
    /// `thinking`, `tool_call`, `tool_result`, `compaction`, `merge` or
    /// `pull`.
    pub kind: String,
    pub text: String,
    pub time_ms: i64,
    /// A revert rewound it (ADR 0029).
    #[serde(default)]
    pub rewound: bool,
    /// On a `tool_call`: what the tool does, read from its input.
    #[serde(default)]
    pub tool: Option<ToolView>,
    /// On a `tool_result`: the call it answers and how it ended.
    #[serde(default)]
    pub outcome: Option<ToolOutcome>,
    /// On an `image`: the picture the entry before it carried.
    #[serde(default)]
    pub image: Option<ImageView>,
    /// On an `artifact`: what the agent showed the person (ADR 0068).
    #[serde(default)]
    pub artifact: Option<ArtifactView>,
    /// On a `usage`: what one of the agent's messages cost.
    #[serde(default)]
    pub usage: Option<UsageView>,
    /// On a `plan`, or a `tool_call` that writes one: its steps.
    #[serde(default)]
    pub plan: Option<Vec<PlanStepView>>,
    /// The subagent transcript the entry is from, by its name; none for the
    /// session's own. A `task` entry names the call that started it.
    #[serde(default)]
    pub side: Option<String>,
    /// On a `task`: news of a subagent or background command.
    #[serde(default)]
    pub task: Option<TaskView>,
    /// On an `auto`: Auto's verdict on a call (ADR 0132).
    #[serde(default)]
    pub auto: Option<AutoView>,
    /// What a page of history left out of the entry, read whole with `whole`:
    /// an image's data, or a long output's start.
    #[serde(default)]
    pub cut: Option<CutView>,
}

/// How much of an entry a page of history left out (see [`cut_for_page`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CutView {
    /// The whole text's lines and bytes; its last lines are what the page kept.
    pub lines: usize,
    pub bytes: usize,
}

/// The most of a tool's output a page of history carries, from its end.
pub const PAGE_OUTPUT: usize = 4 * 1024;

/// `entry` as a page of history carries it: a tool's long output only from
/// its end, where its summary is, and an image without its data. A thread
/// with thousands of reads and screenshots was tens of megabytes to parse.
pub fn cut_for_page(entry: &HistoryEntry) -> HistoryEntry {
    if let Some(image) = entry.image.as_ref().filter(|image| !image.data.is_empty()) {
        let bytes = image.data.len() / 4 * 3;
        return HistoryEntry {
            image: Some(ImageView { data: String::new(), ..image.clone() }),
            cut: Some(CutView { lines: 0, bytes }),
            ..entry.clone()
        };
    }
    if entry.kind != "tool_result" || entry.text.len() <= PAGE_OUTPUT {
        return entry.clone();
    }
    let mut start = entry.text.len() - PAGE_OUTPUT;
    while !entry.text.is_char_boundary(start) {
        start += 1;
    }
    let start = entry.text[start..].find('\n').map_or(start, |at| start + at + 1);
    HistoryEntry {
        text: entry.text[start..].to_owned(),
        cut: Some(CutView { lines: entry.text.lines().count(), bytes: entry.text.len() }),
        ..entry.clone()
    }
}

/// News of work an agent started that runs beside its turn: a subagent, or
/// a command left running in the background. Each says what it knows, and
/// later ones for the same task say more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TaskView {
    /// The agent's id for the task.
    pub id: String,
    /// The tool call that started it, when known.
    pub call: Option<String>,
    /// `subagent` or `background`, when this news says.
    pub kind: Option<String>,
    /// `running`, `completed`, `failed` or `stopped`.
    pub status: String,
    /// A subagent's transcript, by the name its entries' `side` gives.
    pub side: Option<String>,
    /// What the agent said of how it went.
    pub summary: Option<String>,
}

/// Auto's verdict on a call of an agent without an auto mode of its own
/// (ADR 0132).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AutoView {
    /// The tool call it's on.
    pub call: String,
    /// `allow`, `refuse`, `unchecked` (left to the person), `before` (the
    /// same call was allowed earlier) or `granted` (the person allowed it).
    pub verdict: String,
    pub reason: String,
    /// The agent and model that judged, where one did.
    #[serde(default)]
    pub judge: Option<String>,
    /// How long the check took.
    #[serde(default)]
    pub ms: Option<i64>,
}

/// A step of an agent's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PlanStepView {
    pub text: String,
    /// `pending`, `in_progress` or `completed`.
    pub status: String,
}

/// One version of what an agent showed the person: an image in the
/// conversation, or an artifact beside it (ADR 0068).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ArtifactView {
    /// The same for every version of one artifact.
    pub id: String,
    /// Counts up from 1 along the thread's lineage.
    pub version: u32,
    pub title: String,
    /// `html`, `svg`, `markdown`, `mermaid` or `image`.
    pub kind: String,
    pub media_type: String,
    /// The blob holding the content, read with the thread's artifact route.
    pub blob: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Shown in the conversation (`silt_show`) rather than as a card.
    #[serde(default)]
    pub inline: bool,
    /// Words under an image shown in the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// The design system an HTML version was styled with (ADR 0071).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_system: Option<String>,
    /// The blob holding the CSS that system's tokens compiled to, which the
    /// version's frame is given; read with the same route as the content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// What this version changed (ADR 0073).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What the artifact is, as its card says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The capabilities the version's page may use, each with its config
    /// (ADR 0072).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(type = "Record<string, Record<string, unknown>> | null"))]
    pub capabilities: Option<crate::artifact::Capabilities>,
    /// The person this version was saved for, when the page saved itself
    /// rather than an agent making it (ADR 0072).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// An HTML version's runtime contract, which its page's `silt` is
    /// (ADR 0072).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// The files beside an HTML version's page, by path, which its frame
    /// fetches relative to itself (ADR 0074).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<std::collections::BTreeMap<String, crate::artifact::ArtifactFile>>,
    /// An image's width and height, with its orientation applied (ADR 0121).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// An image's smaller copies, smallest first: the conversation shows
    /// the first, the viewer opens on the last (ADR 0121).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<PreviewView>,
}

/// A smaller copy of an image, kept beside it (ADR 0121).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PreviewView {
    pub blob: String,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
}

/// An image or a video kept as a blob rather than in its line: a prompt's,
/// with its previews (ADR 0121).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct StoredMedia {
    pub blob: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// The file's name as it was attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<PreviewView>,
}

impl StoredMedia {
    /// What `blob` is served as, when it's this file or one of its previews.
    pub fn media_type_of(&self, blob: &str, media_type: &str) -> Option<String> {
        if self.blob == blob {
            return Some(media_type.to_owned());
        }
        self.previews.iter().find(|preview| preview.blob == blob).map(|preview| preview.media_type.clone())
    }
}

impl ArtifactView {
    /// What `blob` is served as, when this version names it: its page, the
    /// CSS its design system compiled to, one of its files or previews.
    pub fn media_type_of(&self, blob: &str) -> Option<String> {
        if self.blob == blob {
            return Some(self.media_type.clone());
        }
        if let Some(preview) = self.previews.iter().find(|preview| preview.blob == blob) {
            return Some(preview.media_type.clone());
        }
        if self.style.as_deref() == Some(blob) {
            return Some("text/css".to_owned());
        }
        self.files.as_ref()?.values().find(|file| file.blob == blob).map(|file| file.media_type.clone())
    }
}

/// One artifact on the Artifacts page (ADR 0075): its latest version,
/// the thread it's in, and whether the person pinned it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ArtifactListed {
    pub thread: String,
    pub thread_title: Option<String>,
    pub repo: String,
    pub owner: String,
    /// Whether the thread is the person's own.
    pub mine: bool,
    pub artifact: ArtifactView,
    /// When its latest version was made.
    pub time_ms: i64,
    pub pinned: bool,
    /// Hidden by the thread's owner; shown only when asked for.
    pub archived: bool,
}

/// An artifact the person pinned, kept by their server so it follows
/// them between machines (ADR 0075).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ArtifactPin {
    pub thread: String,
    pub artifact: String,
    #[serde(default)]
    pub pinned: bool,
}

/// The listing as the page shows it: one row per artifact, a fork's copy
/// left out unless it made a version of its own, pinned ones first, then
/// the most recently changed.
pub fn artifact_listing(mut rows: Vec<ArtifactListed>) -> Vec<ArtifactListed> {
    // A version a fork inherited has the same id, version and content as the
    // source's, so the first thread to have it keeps it.
    rows.sort_by(|a, b| a.time_ms.cmp(&b.time_ms).then_with(|| a.thread.cmp(&b.thread)));
    let mut seen = std::collections::HashSet::new();
    rows.retain(|row| seen.insert((row.artifact.id.clone(), row.artifact.version, row.artifact.blob.clone())));
    rows.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| b.time_ms.cmp(&a.time_ms)));
    rows
}

/// The latest version of each artifact among a thread's history `entries`,
/// with when it was made.
pub fn latest_artifacts<'a>(entries: impl IntoIterator<Item = &'a HistoryEntry>) -> Vec<(ArtifactView, i64)> {
    let mut latest: std::collections::BTreeMap<String, (ArtifactView, i64)> = std::collections::BTreeMap::new();
    for entry in entries {
        let Some(artifact) = &entry.artifact else { continue };
        if artifact.inline {
            continue;
        }
        let newer = latest.get(&artifact.id).is_none_or(|(kept, _)| artifact.version > kept.version);
        if newer {
            latest.insert(artifact.id.clone(), (artifact.clone(), entry.time_ms));
        }
    }
    latest.into_values().collect()
}

/// An artifact's content, as its route answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ArtifactContent {
    pub media_type: String,
    /// Base64.
    pub data: String,
}

/// A picture a prompt or a tool's result carried, as its agent recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ImageView {
    /// An image's, or since ADR 0121 a video's.
    pub media_type: String,
    /// Base64; empty when it was too large to show, or kept as a blob.
    pub data: String,
    /// Where a prompt's file is kept, when it isn't in `data` (ADR 0121).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<StoredMedia>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UsageView {
    /// The message it counts; one message may be recorded more than once.
    pub message: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub input: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub output: u64,
}

/// A question an agent asked, with the choices it offered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct QuestionView {
    /// A word or two naming it, such as `Progress`.
    pub header: Option<String>,
    pub question: String,
    pub multi_select: bool,
    pub options: Vec<ChoiceView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChoiceView {
    pub label: String,
    pub description: Option<String>,
}

/// What the person answered to one question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AnswerView {
    pub question: String,
    pub answer: String,
}

/// A tool call as a thread shows it, the same for every agent (ADR 0044).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ToolView {
    pub id: String,
    pub name: String,
    /// `execute`, `read`, `search`, `edit`, `question`, `fetch` or `other`.
    pub kind: String,
    /// The command it ran, the file it read or changed, or what it looked for.
    pub subject: Option<String>,
    /// Where a search looked, or what a command was for.
    pub detail: Option<String>,
    /// The name a subagent was given to be addressed by, beside its kind.
    #[serde(default)]
    pub subagent: Option<String>,
    /// What a question tool asked.
    #[serde(default)]
    pub questions: Vec<QuestionView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ToolOutcome {
    /// The id of the call it answers.
    pub call: String,
    pub failed: bool,
    pub exit_code: Option<i32>,
    /// A question tool's answers.
    #[serde(default)]
    pub answers: Vec<AnswerView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HistoryPage {
    pub thread: String,
    pub total: usize,
    pub entries: Vec<HistoryEntry>,
    /// Which entry `entries` starts at: the one asked for, or an earlier one
    /// that changed since the history the request named as `known`.
    #[serde(default)]
    pub from: Option<usize>,
    /// The history as it is now, to name as `known` next time; a server's
    /// pages name none, and are read whole again.
    #[serde(default)]
    pub version: Option<usize>,
    /// The entries before `from` with news of a task, cut, so a page read
    /// from the history's end knows what was started before it (ADR 0117).
    #[serde(default)]
    pub tasks: Vec<HistoryEntry>,
}

/// Where a page of the last `tail` entries before entry `end` starts: the
/// start of the turn holding the first of them, so it opens on a prompt
/// (ADR 0117).
pub fn tail_from<'a>(entry: impl Fn(usize) -> &'a HistoryEntry, end: usize, tail: usize) -> usize {
    let mut from = end.saturating_sub(tail);
    while from > 0 {
        let at = entry(from);
        if opens_turn(&at.kind) && at.side.is_none() {
            break;
        }
        from -= 1;
    }
    from
}

/// The entries among `before` with news of a task, cut for a page.
pub fn task_news<'a>(before: impl Iterator<Item = &'a HistoryEntry>) -> Vec<HistoryEntry> {
    before.filter(|entry| entry.task.is_some()).map(cut_for_page).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum CommentLocation {
    Entry {
        index: usize,
        excerpt: String,
    },
    /// Where the commented lines are now; `outdated` once they're deleted.
    Lines {
        path: String,
        start: usize,
        end: usize,
        outdated: bool,
        /// Where they are in the base the comments were asked against, when
        /// they're there: a diff shows a comment on deleted lines beside them.
        #[serde(default)]
        before: Option<LineSpan>,
    },
    /// Where the commented text of a doc is now, by character; `outdated`
    /// once it's deleted.
    Doc {
        artifact: String,
        start: usize,
        end: usize,
        excerpt: String,
        outdated: bool,
    },
    /// Where the commented cell of a sheet is now, and what it holds;
    /// `outdated` once its row or column is gone.
    Cell {
        artifact: String,
        sheet: u16,
        address: String,
        excerpt: String,
        outdated: bool,
    },
    /// The element of a page the comment is on, by its anchor (ADR 0085).
    Element {
        artifact: String,
        anchor: String,
    },
    Unknown,
}

/// Lines `start..=end`, 1-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LineSpan {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CommentView {
    pub id: String,
    pub by: String,
    pub time_ms: i64,
    pub text: String,
    pub resolved: bool,
    /// It went to the thread's agent, in a review (ADR 0055).
    #[serde(default)]
    pub sent: bool,
    pub location: CommentLocation,
    /// The conversation under it, oldest first (ADR 0025).
    #[serde(default)]
    pub replies: Vec<ReplyView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReplyView {
    pub id: String,
    pub by: String,
    pub time_ms: i64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TurnInfo {
    /// 1-based, as `silt diff --turn` counts them.
    pub number: usize,
    /// The history entry of the turn's prompt or Silt's notice, or of the
    /// agent going on by itself for a turn it opened.
    pub entry: Option<usize>,
    pub prompt: String,
}

/// Whether a history entry of `kind` starts a turn: a prompt, Silt's
/// notice to the agent, or the agent going on by itself.
pub fn opens_turn(kind: &str) -> bool {
    matches!(kind, "user" | "notice" | "wake")
}

/// A notification, with the thread id as text like everywhere in this API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct InboxEntry {
    pub id: i64,
    pub kind: String,
    pub thread: String,
    pub actor: String,
    pub text: String,
    pub created_ms: i64,
    pub read: bool,
    #[serde(default)]
    pub action: Option<InboxAction>,
    #[serde(default)]
    pub notify: bool,
    /// The server it came from, on a machine signed in to several (ADR
    /// 0032); ids are that server's.
    #[serde(default)]
    pub server: Option<String>,
}

/// A project as the web UI shows it (ADR 0023): the server's record when
/// connected, with this machine's clone of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Project {
    /// The normalized remote that names it.
    pub repo: String,
    pub name: String,
    pub org: Option<String>,
    pub origin_url: Option<String>,
    pub visibility: Option<Visibility>,
    pub default_agent: Option<String>,
    pub default_preset: Option<String>,
    pub git_notes: crate::GitNotes,
    pub forge_comments: bool,
    /// Its threads: those the person can see on the server, or those here.
    pub threads: u32,
    /// Merge requests still open into its threads, as this machine knows them.
    pub open_mrs: u32,
    /// This machine's clone of it.
    pub clone: Option<PathBuf>,
    /// Where its new threads go from this machine (ADR 0032): a server's
    /// URL, or `local`; none for the default server.
    #[serde(default)]
    pub home: Option<String>,
    /// The server this record is from; none for a clone no server knows.
    #[serde(default)]
    pub server: Option<String>,
    /// The workspace it's in on this machine, and why (ADR 0065); none from
    /// a server.
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub workspace_why: Option<String>,
    /// Whether this machine's clone is a folder without git, recorded
    /// through a git directory of Silt's own, whose threads work in it
    /// (ADR 0147).
    #[serde(default)]
    pub no_git: bool,
}

/// Where a new comment goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum CommentOn {
    /// A history entry, by its index.
    Entry { index: usize },
    /// Lines `start..=end` (1-based) of a file as the thread has it now,
    /// or as it was at `base`, a diff base such as `last-turn`: lines the
    /// thread deleted are commented there (ADR 0055).
    Lines {
        path: String,
        start: usize,
        end: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        /// The lines are numbered as a diff with git's rewrites left out
        /// shows them (ADR 0069).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hide_git: bool,
        /// And with other agents' edits left out (ADR 0089).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hide_others: bool,
    },
    /// Lines held by an anchor a pending review comment took when it was
    /// written, so it lands where its text is now (ADR 0066).
    Anchored { anchor: String },
    /// Characters `start..end` of a doc's text as it stands (ADR 0077).
    Doc { artifact: String, start: usize, end: usize },
    /// A sheet's cell, by its address as the sheet stands, `B3`.
    Cell { artifact: String, sheet: u16, address: String },
    /// An element of an HTML artifact's page, by its anchor (ADR 0085).
    Element { artifact: String, anchor: String },
}

/// Where a pending review comment's lines are held, as the daemon anchored
/// them without recording a comment (ADR 0066). The browser keeps it as is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PendingAnchor {
    pub anchor: String,
}

/// Anchors of pending review comments to place in the thread as it is now,
/// and at `base` too, as comments are; with `hide_git` and `hide_others`, as
/// a diff without git's rewrites or other agents' edits numbers the lines
/// (ADR 0069, ADR 0089).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PlaceAnchors {
    #[serde(default)]
    pub base: Option<String>,
    pub anchors: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_git: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_others: bool,
}

impl PlaceAnchors {
    pub fn hide(&self) -> silt_log::Hide {
        silt_log::Hide { git: self.hide_git, others: self.hide_others }
    }
}

/// One of the person's signed-in devices (ADR 0026).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DeviceView {
    pub id: String,
    /// `device`, a machine with a daemon, or `phone`, a paired browser.
    pub kind: String,
    pub name: String,
    pub created_ms: i64,
    pub last_used_ms: i64,
    /// Heard from in the last minute and a half.
    pub online: bool,
    /// The device asking, when a device asks.
    pub this: bool,
    pub capabilities: Capabilities,
    /// The agents it runs, as it last reported them.
    pub agents: Vec<DeviceAgent>,
    /// The agents it could start, to continue a thread there.
    pub startable: Vec<Startable>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DeviceAgent {
    pub thread: String,
    pub title: Option<String>,
    pub agent: String,
    /// The agent's registry id, for its mark; empty where its daemon didn't say.
    pub agent_id: String,
    pub state: AgentState,
}

/// One row of the history graph, newest first in a page (ADR 0029, 0030).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct GraphRow {
    /// The delta it comes from, which no other row shares.
    pub id: String,
    /// `turn`, `commit`, `fork`, `request` or `merge`.
    pub kind: String,
    pub thread: String,
    pub family: String,
    pub time_ms: i64,
    /// A turn's number, or the turn a commit came in.
    pub turn: Option<usize>,
    /// A turn's prompt, a commit's subject or id, a request's or merge's
    /// title.
    pub text: String,
    /// The other thread: a fork's source, a request's target, a merge's
    /// fork.
    pub other: Option<String>,
    /// A request's state: `open`, `approved` or `declined`.
    pub status: Option<String>,
    pub owner: String,
    pub agent: Option<String>,
    /// Its thread is settled for the person.
    pub settled: bool,
    /// A commit's id, beside its subject in `text`.
    #[serde(default)]
    pub commit: Option<String>,
}

/// Which rows of the graph to show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct GraphQuery {
    /// Only this project's threads, by its normalized remote.
    pub project: Option<String>,
    /// Only this family's threads.
    pub family: Option<String>,
    /// Only the threads of this thread's family, by its id; none when it
    /// isn't one the reader may see.
    pub thread: Option<String>,
    /// Only the person's own threads.
    pub mine: bool,
    /// Comma-separated kinds to show; all by default.
    pub kinds: Option<String>,
    /// Settled threads too.
    pub settled: bool,
    /// Rows older than this, for the next page.
    pub before: Option<i64>,
    pub limit: Option<usize>,
}

impl GraphQuery {
    pub const PAGE: usize = 200;

    pub fn shows(&self, kind: &str) -> bool {
        self.kinds.as_deref().is_none_or(|kinds| kinds.split(',').any(|shown| shown.trim() == kind))
    }

    /// Newest first, older than `before`, at most a page.
    pub fn page(&self, mut rows: Vec<GraphRow>) -> Vec<GraphRow> {
        rows.retain(|row| self.before.is_none_or(|before| row.time_ms < before) && (self.settled || !row.settled));
        rows.sort_by(|a, b| b.time_ms.cmp(&a.time_ms).then_with(|| b.id.cmp(&a.id)));
        rows.truncate(self.limit.unwrap_or(Self::PAGE).min(Self::PAGE));
        rows
    }
}

/// A commit a thread made, with the turn it came in (ADR 0030).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct CommitView {
    pub commit: String,
    pub subject: Option<String>,
    pub branch: Option<String>,
    pub turn: Option<usize>,
    pub time_ms: i64,
}

/// Which file of a thread a permalink shows, and at which version (ADR 0031):
/// its frontier as `Frontier`'s text, the thread's head when left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileQuery {
    pub path: String,
    #[serde(default)]
    pub at: Option<String>,
}

/// A merge request's query: `brief=true` leaves out its diff and the fork's
/// conversation, for a list that shows only how much is seen and its guide.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MrQuery {
    #[serde(default)]
    pub brief: bool,
}

/// `details`, a merge request's [`MrDetails`], without its diff and
/// conversation: a queue of reviews read every request's whole diff to show
/// how many files were seen.
pub fn brief_mr(details: &mut serde_json::Value) {
    if let Some(fields) = details.as_object_mut() {
        fields.insert("diff".into(), serde_json::Value::String(String::new()));
        fields.insert("conversation".into(), serde_json::Value::Array(Vec::new()));
    }
}

/// A diff's query: `git=hide` leaves out what git itself rewrote, as a
/// checkout, pull or stash does (ADR 0069).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitQuery {
    #[serde(default)]
    pub git: Option<String>,
    /// `hide` leaves out the edits of other agents working in the same
    /// clone (ADR 0089).
    #[serde(default)]
    pub others: Option<String>,
}

impl GitQuery {
    pub fn hide(&self) -> silt_log::Hide {
        silt_log::Hide { git: self.git.as_deref() == Some("hide"), others: self.others.as_deref() == Some("hide") }
    }
}

/// One file of a diff, without the diff: what a page lists before it asks
/// for a file's lines, as a diff of thousands of files is too large to read
/// whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DiffStat {
    /// Its new path, or its old one when deleted.
    pub path: String,
    /// Where it was before it moved.
    pub old_path: Option<String>,
    pub added: u32,
    pub removed: u32,
    pub binary: bool,
    /// How long its part of the diff is, in bytes.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Its sizes when it's over the record limit on either side, never read
    /// (ADR 0146); `binary` too then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecorded: Option<UnrecordedSizes>,
    /// The version no one has, on either side (ADR 0146); `binary` too then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_kept: Option<NotKeptFile>,
}

/// A diffed file's sizes, on the sides where it's unrecorded: over the
/// record limit, kept by path and size (ADR 0146).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UnrecordedSizes {
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub old: Option<u64>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub new: Option<u64>,
}

impl UnrecordedSizes {
    /// As a diff and the web UI say it: `2.41 GB`, or `1.20 GB → 1.31 GB`.
    pub fn shown(self) -> String {
        match (self.old, self.new) {
            (Some(old), Some(new)) => format!("{} → {}", size_of(old), size_of(new)),
            (Some(size), None) | (None, Some(size)) => size_of(size),
            (None, None) => String::new(),
        }
    }
}

/// A size as the web UI's `sizeOf` writes it.
pub fn size_of(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    #[expect(clippy::cast_precision_loss, reason = "shown to two decimals")]
    let scaled = |unit: u64| bytes as f64 / unit as f64;
    match bytes {
        _ if bytes < KB => format!("{bytes} B"),
        _ if bytes < MB => format!("{} KB", scaled(KB).round()),
        _ if bytes < GB => format!("{:.1} MB", scaled(MB)),
        _ => format!("{:.2} GB", scaled(GB)),
    }
}

/// The turns that last wrote a file's lines, as a diff's new side numbers
/// them: runs of lines from one turn. Lines from git, or from before the
/// thread's first turn, are in none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileTurns {
    pub path: String,
    pub runs: Vec<TurnRun>,
}

/// Lines `start` to `end`, from 1 and inclusive, last written in `turn`,
/// counted as the thread's turns are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TurnRun {
    pub start: u32,
    pub end: u32,
    pub turn: u32,
}

/// Whether a thread's file was marked seen as it is now, or changed since
/// (ADR 0067).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Seen {
    Seen,
    Changed,
}

/// A file of a thread's diff marked seen: whether it changed since, and
/// which of its lines are new since, as the diff's new side numbers them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileSeen {
    pub path: String,
    pub seen: Seen,
    pub new_lines: Vec<LineSpan>,
}

/// The files of a thread's diff the person marked seen, and the version the
/// diff was read at, which a new mark names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ThreadSeenView {
    pub head: String,
    pub files: Vec<FileSeen>,
}

/// A file of a thread marked seen, or not, as it was at `at`, a version the
/// review read (ADR 0067).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MarkSeen {
    pub path: String,
    pub seen: bool,
    pub at: String,
}

/// A file as a permalink shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileAt {
    pub path: String,
    /// The version shown, for a link that keeps showing it.
    pub at: String,
    /// `None` for a binary file.
    pub text: Option<String>,
    /// A binary file that's an image or a video, read by its blob (ADR 0121).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<FileMedia>,
    /// A file over the record limit, never read (ADR 0146).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecorded: Option<UnrecordedFile>,
    /// A binary file whose version no one has (ADR 0146).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_kept: Option<NotKeptFile>,
}

/// A version of a binary file no one has: the machine holding it back
/// until Hand off saw it change before it was uploaded (ADR 0146).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NotKeptFile {
    /// Its size, when known.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub size: Option<u64>,
    /// The machine it changed on, by its name, when known.
    pub from: Option<String>,
    /// It changed on the machine answering.
    pub here: bool,
}

impl NotKeptFile {
    /// The machine it changed on, as Silt says it.
    pub fn machine(&self) -> &str {
        match &self.from {
            _ if self.here => "this machine",
            Some(name) => name,
            None => "another machine",
        }
    }

    /// As a diff says it: `40.0 MB (changed on desktop before it was
    /// uploaded)`.
    pub fn shown(&self) -> String {
        let why = format!("(changed on {} before it was uploaded)", self.machine());
        match self.size {
            Some(size) => format!("{} {why}", size_of(size)),
            None => why,
        }
    }
}

/// A permalink's file that's over the record limit: Silt has its path and
/// size only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UnrecordedFile {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// The machine answering can record it: it has the thread's checkout,
    /// and the version shown is the thread's current one.
    pub recordable: bool,
}

/// A file revert or a fork couldn't write as the turn left it, left as it
/// is on disk: the rest are written all the same (ADR 0146).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Unrestored {
    pub path: String,
    /// Its size, when known.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub size: Option<u64>,
    pub why: Unrestorable,
}

/// Why a file's content as a turn left it can't be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Unrestorable {
    /// Over the record limit then: never read.
    Unrecorded,
    /// Its content isn't on this machine, and couldn't be fetched.
    Missing,
    /// It changed on the machine holding it before it was uploaded, so no
    /// one has it.
    NotKept,
}

/// How far recording a file over the record limit has read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Recording {
    pub path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub read: u64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
}

/// A file recorded on request, over the record limit (ADR 0146).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Recorded {
    pub thread: String,
    pub path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Recorded as text, rather than whole.
    pub text: bool,
}

/// A file page's image or video (ADR 0121).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileMedia {
    pub blob: String,
    pub media_type: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
}

/// A read-only link to a thread (ADR 0027).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ThreadLink {
    pub id: i64,
    pub created_ms: i64,
    pub expires_ms: i64,
    /// Shows the thread as it was when made, not as it goes on.
    pub frozen: bool,
    pub revoked: bool,
    /// Only when just made: the server keeps no copy of the token.
    #[serde(default)]
    pub url: Option<String>,
    /// The one artifact it shows, rather than the conversation (ADR 0068).
    #[serde(default)]
    pub artifact: Option<LinkedArtifact>,
}

/// An artifact a read-only link shows: one version, or with none the
/// latest when it's opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LinkedArtifact {
    pub id: String,
    #[serde(default)]
    pub version: Option<u32>,
}

/// What a new link is: for how many days (1, 7 or 30), and whether frozen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct NewLink {
    pub days: u32,
    #[serde(default)]
    pub frozen: bool,
    /// A link to one artifact of the thread rather than its conversation.
    #[serde(default)]
    pub artifact: Option<LinkedArtifact>,
}

/// A one-time code that signs a phone in (ADR 0028), to show as a QR code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PhonePairing {
    pub code: String,
    /// What the QR code holds: the page that signs the phone in.
    pub url: String,
    /// The QR code, as an SVG image.
    pub qr_svg: String,
    pub expires_ms: i64,
}

/// Renames a device or changes what it may do; what's left out stays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct DeviceChange {
    pub name: Option<String>,
    pub capabilities: Option<Capabilities>,
}

#[cfg(test)]
mod tests {
    use silt_types::ThreadId;

    use super::*;
    use crate::Stamped;

    fn row(id: &str, kind: &str, time_ms: i64, settled: bool) -> GraphRow {
        GraphRow {
            id: id.into(),
            kind: kind.into(),
            thread: "t".into(),
            family: "f".into(),
            time_ms,
            turn: None,
            text: String::new(),
            other: None,
            status: None,
            owner: "alice".into(),
            agent: None,
            settled,
            commit: None,
        }
    }

    #[test]
    fn a_graph_page_is_newest_first_before_its_cursor_and_hides_settled_threads() {
        let rows =
            vec![row("a", "turn", 1, false), row("b", "commit", 3, false), row("c", "turn", 2, true), row("d", "fork", 4, false)];
        let ids = |rows: Vec<GraphRow>| rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
        assert_eq!(ids(GraphQuery::default().page(rows.clone())), ["d", "b", "a"]);
        let older = GraphQuery { before: Some(4), settled: true, limit: Some(2), ..GraphQuery::default() };
        assert_eq!(ids(older.page(rows)), ["b", "c"]);
        let kinds = GraphQuery { kinds: Some("turn, fork".into()), ..GraphQuery::default() };
        assert!(kinds.shows("turn") && kinds.shows("fork") && !kinds.shows("commit"));
        assert!(GraphQuery::default().shows("merge"));
    }

    #[test]
    fn a_change_from_the_web_ui_sets_only_what_it_names() {
        let thread = ThreadId(3);
        let change = StateChange { pinned: Some(true), snooze: None, settled: None, seen: true, reviewed_turn: None };
        let state = change.stamped(thread, 50);
        assert_eq!(state.pinned, Some(Stamped { value: true, at_ms: 50 }));
        assert_eq!((state.snooze, state.settled), (None, None));
        assert_eq!(state.seen_ms, Some(Stamped { value: 50, at_ms: 50 }));

        let snoozed = StateChange { snooze: Some(Snooze { until: Some(900), wake_on_activity: true }), ..StateChange::default() };
        let mut both = state.clone();
        both.merge(&snoozed.stamped(thread, 60));
        let shown = Mine::of(Some(&both));
        assert!(shown.pinned && shown.wake_on_activity && !shown.settled);
        assert_eq!((shown.snoozed_until, shown.snoozed_at, shown.seen_ms), (Some(900), Some(60), Some(50)));
        assert_eq!(Mine::of(None), Mine::default());
    }
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    #[test]
    fn a_tail_starts_at_the_prompt_of_the_turn_it_begins_in() {
        let kinds = ["user", "assistant", "tool_call", "user", "assistant", "tool_call", "tool_result", "assistant"];
        let mut entries: Vec<HistoryEntry> = kinds.iter().map(|kind| entry(kind, String::new())).collect();
        assert_eq!(tail_from(|at| &entries[at], entries.len(), 2), 3, "back to the second prompt");
        assert_eq!(tail_from(|at| &entries[at], entries.len(), 5), 3, "already on it");
        assert_eq!(tail_from(|at| &entries[at], entries.len(), 6), 0, "back to the first");
        assert_eq!(tail_from(|at| &entries[at], 3, 1), 0, "before entry 3");
        assert_eq!(tail_from(|at| &entries[at], entries.len(), 100), 0);
        entries[3].side = Some("agent-1".into());
        assert_eq!(tail_from(|at| &entries[at], entries.len(), 2), 0, "a subagent's prompt opens no turn of the thread's");
    }

    #[test]
    fn task_news_is_kept_cut_and_nothing_else() {
        let mut started = entry("tool_result", "x".repeat(PAGE_OUTPUT * 3));
        started.task = Some(TaskView {
            id: "b1".into(),
            call: Some("toolu_1".into()),
            kind: Some("background".into()),
            status: "running".into(),
            side: None,
            summary: None,
        });
        let entries = [entry("user", "go".into()), started, entry("assistant", "done".into())];
        let news = task_news(entries.iter());
        assert_eq!(news.len(), 1);
        assert!(news[0].text.len() < PAGE_OUTPUT * 2, "cut as a page carries it");
    }

    fn entry(kind: &str, text: String) -> HistoryEntry {
        HistoryEntry {
            index: 0,
            thread: "t".into(),
            origin: "own".into(),
            kind: kind.into(),
            text,
            time_ms: 0,
            rewound: false,
            tool: None,
            outcome: None,
            image: None,
            artifact: None,
            usage: None,
            plan: None,
            side: None,
            task: None,
            auto: None,
            cut: None,
        }
    }

    #[test]
    fn a_page_keeps_a_long_outputs_last_lines_and_says_what_it_left_out() {
        let text: String = (0..5000).map(|line| format!("line {line}\n")).collect();
        let cut = cut_for_page(&entry("tool_result", text.clone()));
        assert!(cut.text.len() <= PAGE_OUTPUT);
        assert!(cut.text.starts_with("line "), "starts at a line: {:?}", &cut.text[..20]);
        assert!(cut.text.ends_with("line 4999\n"));
        assert_eq!(cut.cut, Some(CutView { lines: 5000, bytes: text.len() }));
        let short = entry("tool_result", "ok".into());
        assert_eq!(cut_for_page(&short), short);
        let said = entry("assistant", text);
        assert_eq!(cut_for_page(&said), said, "only tools' outputs");
    }

    #[test]
    fn a_page_leaves_an_images_data_out() {
        let mut image = entry("image", String::new());
        image.image = Some(ImageView { media_type: "image/png".into(), data: "AAAA".repeat(100), stored: None });
        let cut = cut_for_page(&image);
        assert_eq!(cut.image.as_ref().map(|image| image.data.as_str()), Some(""));
        assert_eq!(cut.cut, Some(CutView { lines: 0, bytes: 300 }));
    }
}

/// A project's record limit, and what sets it (ADR 0146): files over it are
/// recorded by path and size, never read. Workspaces are a machine's, so a
/// server has none to answer with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RecordLimitView {
    /// The workspace it's in.
    pub workspace: String,
    /// The workspace's own limit; `None` takes the default.
    pub workspace_mib: Option<u32>,
    /// The project's own, above the workspace's.
    pub project_mib: Option<u32>,
    /// What capture holds to.
    pub effective_mib: u32,
    pub default_mib: u32,
}

/// Sets a record limit: a project's, when `repo` names one, else
/// `workspace`'s. `None` drops it, for the one under it to apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SetRecordLimit {
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    pub mib: Option<u32>,
}

/// How far this machine is behind in recording a thread's files, for the
/// Changes tab to say so (ADR 0169). A server records none, so it's never
/// behind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FilesBehind {
    /// Files found changed and not recorded yet.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub files: u64,
    /// Whether something asked of the thread's checkouts has waited more
    /// than a moment, with no count of files to give yet.
    pub looking: bool,
}

/// A file of the thread whose content isn't here yet: a checkout leaves it
/// as it is on disk until it arrives (ADR 0146). On a server, a file whose
/// content it doesn't hold whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct WaitingFile {
    pub path: String,
    /// What's missing is its text base, not a binary's content.
    pub text: bool,
    /// Its size, once known.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub size: Option<u64>,
    /// How much of it has arrived: here while it's `arriving`, on the server
    /// while it's `uploading`.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub received: u64,
    pub why: Waiting,
}

/// Why a file's content isn't here yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Waiting {
    /// The server hasn't been asked yet.
    Asking,
    /// The server has it whole, and it's being fetched.
    Arriving,
    /// `from` is uploading it.
    Uploading { from: Option<String> },
    /// Not on the server at all: held back on `from` until it hands off, or
    /// not sent yet.
    NotUploaded { from: Option<String> },
    /// The server won't keep it.
    Refused { reason: String },
    /// It changed on `from` before anything uploaded it, so no one has it.
    NotKept { from: Option<String> },
    /// The server couldn't be asked.
    Unreachable { error: String },
}

impl Waiting {
    /// Why, from what the server says of the blob.
    pub fn from_state(state: &crate::BlobState) -> Self {
        let from = state.from.clone();
        if let Some(reason) = &state.refused {
            Waiting::Refused { reason: reason.clone() }
        } else if state.not_kept {
            Waiting::NotKept { from }
        } else if state.stored {
            Waiting::Arriving
        } else if state.received > 0 || state.damaged {
            Waiting::Uploading { from }
        } else {
            Waiting::NotUploaded { from }
        }
    }
}

/// Lists waiting files in path order.
pub fn waiting_listing(mut files: Vec<WaitingFile>) -> Vec<WaitingFile> {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.dedup_by(|a, b| a.path == b.path);
    files
}

/// A file of the thread held back on a machine until Hand off (ADR 0146).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HeldFile {
    pub path: String,
    /// Its size, once known.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub size: Option<u64>,
}

/// The thread's files that only one machine has: "3 files, 76 GB, only on
/// desktop".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OnlyOn {
    /// The machine, by its name, when known.
    pub device: Option<String>,
    /// It's the machine answering.
    pub here: bool,
    pub files: Vec<HeldFile>,
    /// What the files whose size is known come to.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// The machine is uploading some of them now.
    pub handing_off: bool,
}

impl OnlyOn {
    pub fn new(device: Option<String>, here: bool, mut files: Vec<HeldFile>) -> Self {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files.dedup_by(|a, b| a.path == b.path);
        let size = files.iter().filter_map(|file| file.size).sum();
        Self { device, here, files, size, handing_off: false }
    }
}

/// Where one file of a Hand off is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HandoffFileState {
    /// Waits its turn.
    Next,
    /// Uploading now.
    Moving,
    /// The server has it.
    Done,
    /// The server won't keep it.
    Refused { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HandoffFile {
    pub path: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// How much of it the server has.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub sent: u64,
    pub state: HandoffFileState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum HandoffState {
    Uploading,
    /// Stopped by the person, or by an error; Hand off again goes on from
    /// what the server has.
    Stopped,
    Done,
}

/// This machine's latest Hand off of the thread: what it sends, how far it
/// got, and what wasn't kept (ADR 0146). Only a daemon has one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HandoffRun {
    pub state: HandoffState,
    /// Why it stopped, when an error stopped it.
    pub error: Option<String>,
    pub files: Vec<HandoffFile>,
    /// Files whose held-back version changed or went before it was
    /// uploaded, so no one has that version.
    pub not_kept: Vec<String>,
    /// When it finished or stopped, in ms since the epoch.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub ended_ms: Option<i64>,
}

impl HandoffRun {
    /// How much the server has, of how much in all.
    pub fn progress(&self) -> (u64, u64) {
        self.files.iter().fold((0, 0), |(sent, size), file| (sent + file.sent, size + file.size))
    }
}

/// The thread's Handoff section: what's only on which machine, and this
/// machine's Hand off. Both serving modes answer with it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HandoffView {
    /// The answering machine's own held-back files first, when it's a
    /// machine whose thread has a server to hand them off to, then each
    /// other machine's.
    pub only_on: Vec<OnlyOn>,
    pub run: Option<HandoffRun>,
}

/// The Handoff section from the machine's own held-back files, when it's a
/// machine, and the files waiting for content that another machine holds.
pub fn handoff_view(here: Option<OnlyOn>, waiting: &[WaitingFile], run: Option<HandoffRun>) -> HandoffView {
    let mut elsewhere: Vec<(Option<String>, Vec<HeldFile>, bool)> = Vec::new();
    for file in waiting {
        let (from, moving) = match &file.why {
            Waiting::NotUploaded { from } => (from.clone(), false),
            Waiting::Uploading { from } => (from.clone(), true),
            Waiting::Refused { .. } => (None, false),
            _ => continue,
        };
        // A refused file is still on the machine that named it, which the
        // reason doesn't carry; it counts with that machine's when there's one.
        let held = HeldFile { path: file.path.clone(), size: file.size };
        match elsewhere.iter_mut().find(|(device, ..)| *device == from) {
            Some((_, files, handing_off)) => {
                files.push(held);
                *handing_off |= moving;
            }
            None => elsewhere.push((from, vec![held], moving)),
        }
    }
    if elsewhere.len() > 1
        && let Some(at) = elsewhere.iter().position(|(device, ..)| device.is_none())
    {
        let (_, refused, _) = elsewhere.remove(at);
        elsewhere[0].1.extend(refused);
    }
    elsewhere.sort_by(|a, b| a.0.cmp(&b.0));
    let others =
        elsewhere.into_iter().map(|(device, files, handing_off)| OnlyOn { handing_off, ..OnlyOn::new(device, false, files) });
    HandoffView { only_on: here.into_iter().chain(others).collect(), run }
}

#[cfg(test)]
mod waiting_tests {
    use super::*;
    use crate::BlobState;

    #[test]
    fn why_a_file_waits_follows_what_the_server_says() {
        let from = Some("desktop".to_owned());
        let state = |change: fn(&mut BlobState)| {
            let mut state = BlobState { from: from.clone(), ..BlobState::default() };
            change(&mut state);
            Waiting::from_state(&state)
        };
        assert_eq!(state(|_| {}), Waiting::NotUploaded { from: from.clone() });
        assert_eq!(state(|s| s.received = 10), Waiting::Uploading { from: from.clone() });
        assert_eq!(state(|s| s.damaged = true), Waiting::Uploading { from: from.clone() });
        assert_eq!(state(|s| s.stored = true), Waiting::Arriving);
        assert_eq!(state(|s| s.not_kept = true), Waiting::NotKept { from: from.clone() });
        // Refused wins: the server won't keep it whatever else it knows.
        assert_eq!(
            state(|s| {
                s.refused = Some("over 2 GiB".into());
                s.received = 10;
            }),
            Waiting::Refused { reason: "over 2 GiB".into() }
        );
    }

    #[test]
    fn the_handoff_view_groups_what_other_machines_hold() {
        let file = |path: &str, size, why| WaitingFile { path: path.into(), text: false, size, received: 0, why };
        let desktop = Some("desktop".to_owned());
        let waiting = [
            file("b.mov", Some(30), Waiting::NotUploaded { from: desktop.clone() }),
            file("a.uasset", Some(50), Waiting::Uploading { from: desktop.clone() }),
            file("c.psd", None, Waiting::Refused { reason: "over 32 GB".into() }),
            file("d.bin", Some(9), Waiting::Arriving),
            file("e.bin", Some(9), Waiting::NotKept { from: desktop.clone() }),
        ];
        let view = handoff_view(None, &waiting, None);
        let paths: Vec<&str> = view.only_on[0].files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(view.only_on.len(), 1, "{view:?}");
        assert_eq!(view.only_on[0].device, desktop);
        assert_eq!(paths, ["a.uasset", "b.mov", "c.psd"], "what has arrived or is gone isn't only on desktop");
        assert_eq!(view.only_on[0].size, 80, "a size not known yet adds nothing");
        assert!(view.only_on[0].handing_off, "a.uasset is uploading");

        let here = OnlyOn::new(Some("laptop".into()), true, vec![HeldFile { path: "x.bin".into(), size: Some(10) }]);
        let view = handoff_view(Some(here), &[], None);
        assert!(view.only_on[0].here, "this machine's own come first");
    }
}

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn sizes_are_said_as_the_web_ui_says_them() {
        assert_eq!(size_of(512), "512 B");
        assert_eq!(size_of(18_000), "18 KB");
        assert_eq!(size_of(3 << 20), "3.0 MB");
        assert_eq!(size_of(2_587_885_568), "2.41 GB");
        let changed = UnrecordedSizes { old: Some(1_288_490_189), new: Some(1_406_669_210) };
        assert_eq!(changed.shown(), "1.20 GB → 1.31 GB");
    }
}
