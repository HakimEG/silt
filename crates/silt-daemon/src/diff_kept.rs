//! A thread's `DiffStats` kept while its files stay as they are
//! (ADR 0169). A page asks for them again after every delta, and most
//! deltas are an agent's lines, which change no file: counting a large
//! thread's files again for each would hold up whoever answers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use silt_log::{ConvOp, Delta, Hide, Op};
use silt_proto::view::DiffStat;
use silt_types::{DeltaSpan, FamilyId, ThreadId};

use crate::core::{Core, CoreError};
use crate::views::{TurnRange, git_base};

/// How many diffs' stats are kept: the few a page shows at once.
const KEPT: usize = 16;

/// How long one is kept at most. What a diff reads outside the log, such
/// as whether a blob was kept, clears them when it changes; this bounds
/// what that misses.
const KEPT_FOR: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Asked {
    thread: ThreadId,
    turn: Option<usize>,
    to_turn: Option<usize>,
    base: Option<String>,
    hide: (bool, bool),
}

struct Kept {
    family: FamilyId,
    /// How long the log was when these were counted, and its last delta
    /// then: the log has only grown since if that delta is still there.
    len: usize,
    last: Option<DeltaSpan>,
    at: Instant,
    stats: Vec<DiffStat>,
}

#[derive(Default)]
pub(crate) struct KeptStats(HashMap<Asked, Kept>, Counted);

/// How many times stats were counted rather than found kept.
type Counted = u64;

impl KeptStats {
    /// Forgets what's kept of `family`, whose copy here was replaced or
    /// let go of.
    pub(crate) fn forget(&mut self, family: FamilyId) {
        self.0.retain(|_, kept| kept.family != family);
    }

    /// Forgets everything: something a diff reads outside the log changed.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// Whether a delta leaves every diff of its family as it was: an agent's
/// own lines, which are most of what a turn appends.
fn changes_no_diff(delta: &Delta) -> bool {
    matches!(delta.op, Op::Conv(ConvOp::Native { .. }))
}

impl Core {
    /// [`Self::diff_stats`], counted once for each state of the files.
    pub(crate) fn diff_stats_kept(
        &mut self,
        thread: ThreadId,
        turns: TurnRange,
        base: Option<&str>,
        hide: Hide,
    ) -> Result<Vec<DiffStat>, CoreError> {
        // Against a branch, the diff is of git's state, which no delta tells of.
        if base.and_then(git_base).is_some() {
            return self.diff_stats(thread, turns, base, hide);
        }
        let asked = Asked {
            thread,
            turn: turns.turn,
            to_turn: turns.to_turn,
            base: base.map(str::to_owned),
            hide: (hide.git, hide.others),
        };
        let family_id = self.thread_records()[&thread].family;
        let Some(family) = self.families.get(&family_id) else {
            return self.diff_stats(thread, turns, base, hide);
        };
        let log = family.log();
        let (len, last) = (log.len(), log.last().map(|delta| delta.span));
        if let Some(kept) = self.kept_stats.0.get_mut(&asked) {
            let grown_only = kept.len <= len && (kept.len == 0 || log.get(kept.len - 1).map(|delta| delta.span) == kept.last);
            if grown_only && kept.at.elapsed() < KEPT_FOR && log[kept.len..].iter().all(changes_no_diff) {
                (kept.len, kept.last) = (len, last);
                return Ok(kept.stats.clone());
            }
        }
        let stats = self.diff_stats(thread, turns, base, hide)?;
        self.kept_stats.1 += 1;
        if self.kept_stats.0.len() >= KEPT {
            self.kept_stats.0.clear();
        }
        self.kept_stats.0.insert(asked, Kept { family: family_id, len, last, at: Instant::now(), stats: stats.clone() });
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use silt_log::{Author, SessionFile};

    use super::*;
    use crate::protocol::{Request, Response};
    use crate::sides::tests::{Pair, SESSION, on_a_deep_stack};

    /// The paths of the thread's diff, as a page is answered.
    async fn stats(pair: &mut Pair) -> Vec<String> {
        let thread = pair.thread.to_string();
        let asked = Request::DiffStats { thread, turn: None, to_turn: None, base: None, hide_git: false, hide_others: false };
        let Response::Ok { data } = pair.ask(asked).await else {
            panic!("the stats are answered");
        };
        let stats: Vec<DiffStat> = serde_json::from_value(data).expect("stats");
        stats.into_iter().map(|stat| stat.path).collect()
    }

    /// Has the session's tool `tool` write `name`, and waits for it to be
    /// recorded.
    async fn tool_writes(pair: &mut Pair, tool: &str, name: &str) {
        let _started = pair.hook("PreToolUse", json!({"tool_name": "Bash", "tool_use_id": tool}));
        std::fs::write(pair.root.join(name), "written\n").expect("writes");
        let _ended = pair.hook("PostToolUse", json!({"tool_name": "Bash", "tool_use_id": tool}));
        pair.settle().await;
    }

    #[test]
    fn a_threads_stats_are_counted_again_only_when_its_files_change() {
        on_a_deep_stack(|| async {
            let mut pair = Pair::start().await;
            let _prompt = pair.hook("UserPromptSubmit", json!({"prompt": "write them"}));
            tool_writes(&mut pair, "t1", "one.txt").await;
            assert_eq!(stats(&mut pair).await, ["one.txt"]);
            assert_eq!((pair.files.kept_stats.1, pair.agent.kept_stats.1), (1, 0), "the files' side answers a diff");

            // The agent's lines change no file.
            let session = pair.agent.session(SESSION).expect("its session").reference();
            for line in ["{\"said\":1}", "{\"said\":2}"] {
                let said = ConvOp::Native { session: session.clone(), file: SessionFile::Main, line: line.to_owned() };
                pair.agent.append_conv(pair.family, pair.thread, Author::User, said).await.expect("appends");
                pair.settle().await;
                assert_eq!(stats(&mut pair).await, ["one.txt"]);
            }
            assert_eq!(pair.files.kept_stats.1, 1, "not counted again for them");

            tool_writes(&mut pair, "t2", "two.txt").await;
            assert_eq!(stats(&mut pair).await, ["one.txt", "two.txt"]);
            assert_eq!(pair.files.kept_stats.1, 2);
        });
    }
}
