//! The files' side's doorway (ADR 0169). What an agent's work asks of its
//! checkout, as a tool or a turn ends, a hook names the files its tool
//! wrote, or a tool is about to edit one, comes through here and nowhere
//! else, so the conversation's code never reaches into a checkout itself:
//! what's asked here is what the files' side is sent once it has a loop of
//! its own. A test holds the agent's side's modules to it.

use std::path::PathBuf;

use silt_log::{Author, GitOp, Op, SessionRef, TurnMark};
use silt_store::CheckoutId;
use silt_types::{FamilyId, ThreadId};

use crate::core::{Core, CoreError};
use crate::files_queue::{ToolEnded, Work};

impl Core {
    /// Whether this process holds `checkout`, to ask anything of it.
    pub(crate) fn holds_checkout(&self, checkout: CheckoutId) -> bool {
        self.checkouts.contains_key(&checkout)
    }

    /// A tool or a turn ended in `checkout`: what changed there since was
    /// made by it, in every thread whose agent works in that clone
    /// (ADR 0089). Who that is is settled now; the comparing is queued.
    pub(crate) async fn scan_ended(&mut self, checkout: CheckoutId) -> Result<(), CoreError> {
        for row in self.rows_sharing(checkout) {
            let author = self.author_for(row);
            self.files.push(row, Work::Scan { author });
        }
        self.files_asked().await
    }

    /// The same for the thread's own checkout alone, as its sessions end or
    /// are taken over.
    pub(crate) async fn scan_ended_here(&mut self, checkout: CheckoutId) -> Result<(), CoreError> {
        if !self.holds_checkout(checkout) {
            return Ok(());
        }
        let author = self.author_for(checkout);
        self.ask_files(checkout, Work::Scan { author }).await
    }

    /// A file tool of the session ended, naming the files it wrote: those
    /// are compared, and what changed in them is that session's, whoever
    /// else has a tool open (ADR 0089).
    pub(crate) async fn scan_named(
        &mut self,
        checkout: CheckoutId,
        paths: Vec<PathBuf>,
        session_id: &str,
    ) -> Result<(), CoreError> {
        self.deciding = Some(session_id.to_owned());
        for row in self.rows_sharing(checkout) {
            let author = self.author_for(row);
            self.files.push(row, Work::Named { paths: paths.clone(), author });
        }
        self.deciding = None;
        self.files_asked().await
    }

    /// Does what was just queued, unless this is a daemon, which gets to
    /// it after the event that asked.
    async fn files_asked(&mut self) -> Result<(), CoreError> {
        if self.defers_files { Ok(()) } else { Box::pin(self.work_through_files()).await }
    }

    /// A tool is about to edit `paths`: they're read first, so what they
    /// held before the edit is recorded as it was.
    pub(crate) async fn read_ahead(&mut self, checkout: CheckoutId, paths: &[PathBuf]) -> Result<(), CoreError> {
        if !self.holds_checkout(checkout) {
            return Ok(());
        }
        self.capture_ahead(checkout, paths).await
    }

    /// `checkout` and the other checkouts at its path, if it's held.
    fn rows_sharing(&self, checkout: CheckoutId) -> Vec<CheckoutId> {
        if !self.holds_checkout(checkout) {
            return Vec::new();
        }
        std::iter::once(checkout).chain(self.sharing(checkout)).collect()
    }

    /// Keeps the git state a tool call starts at, and asks when it ends
    /// whether git rewrote the worktree meanwhile, so the edits credited to
    /// it read as git's (ADR 0069). In the shared step, as a hook's process
    /// may see the start and another the end (ADR 0018).
    pub(crate) async fn tool_git(&mut self, session_id: &str, mark: &TurnMark) -> Result<(), CoreError> {
        let Some(session) = self.session(session_id) else {
            return Ok(());
        };
        let (reference, family, thread, checkout) =
            (session.reference(), session.family, session.record.thread, session.record.checkout_id);
        let Some(repo) = self.checkouts.get(&checkout).map(|checkout| &checkout.repo) else {
            return Ok(());
        };
        let ended = match mark {
            TurnMark::ToolStarted { tool_use_id, .. } => {
                let state = repo.git_state().to_string();
                self.store.put_tool_git_state(&reference.agent, &reference.id, tool_use_id, &state).await?;
                return Ok(());
            }
            TurnMark::ToolFinished { tool_use_id } => Some(tool_use_id.clone()),
            TurnMark::Stopped => self.open_tool(session_id).map(str::to_owned),
            TurnMark::PromptSubmitted => return Ok(()),
        };
        let started = match &ended {
            Some(tool) => self.store.take_tool_git_state(&reference.agent, &reference.id, tool).await?,
            None => None,
        };
        if matches!(mark, TurnMark::Stopped) {
            self.store.forget_tool_git_states(&reference.agent, &reference.id).await?;
        }
        let (Some(tool_use_id), Some(started)) = (ended, started) else {
            return Ok(());
        };
        let Ok(started) = started.parse::<silt_git::GitState>() else {
            return Ok(());
        };
        // After the tool's own scan, as what it edited is read from the log.
        self.ask_files(checkout, Work::ToolGit(ToolEnded { session: reference, family, thread, tool_use_id, started })).await
    }

    /// Records that git rewrote the worktree during a tool call, if it did.
    pub(crate) async fn tool_ended_git(&mut self, checkout: CheckoutId, ended: ToolEnded) -> Result<(), CoreError> {
        let ToolEnded { session, family, thread, tool_use_id, started } = ended;
        let repo = &self.checkout(checkout)?.repo;
        let rewritten = repo.rewritten_since(&started)
            || (started.has_stash() && repo.applied_from_stash(&self.paths_edited_by(family, thread, &session, &tool_use_id)));
        if !rewritten || !self.families().contains_key(&family) {
            return Ok(());
        }
        let head = self.families()[&family].thread_head(thread);
        self.append_files_op(family, thread, head, Op::Git(GitOp::Rewrote { session, tool_use_id })).await?;
        Ok(())
    }

    /// The files of `thread`, as it has them now, that the session's tool
    /// call edited.
    fn paths_edited_by(&self, family: FamilyId, thread: ThreadId, session: &SessionRef, tool_use_id: &str) -> Vec<String> {
        let Some(family) = self.families().get(&family) else {
            return Vec::new();
        };
        let by_tool = |author: &Author| matches!(author, Author::Agent { session: id, tool_use_id: Some(tool), .. } if *id == session.id && tool == tool_use_id);
        let inodes: std::collections::HashSet<silt_crdt::InodeId> = family
            .log()
            .iter()
            .rev()
            .filter(|delta| delta.thread == thread && by_tool(&delta.author))
            .filter_map(crate::core::touched_inode)
            .collect();
        family
            .thread_view(thread)
            .paths()
            .iter()
            .filter(|(_, inode)| inodes.contains(inode))
            .map(|(path, _)| path.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    /// The modules of the agent's side: the conversation, its agents and
    /// what they ask each other.
    const AGENTS_SIDE: [&str; 9] =
        ["acp.rs", "asks.rs", "capture.rs", "judges.rs", "peers.rs", "queue.rs", "recorder.rs", "sessions.rs", "spool.rs"];

    /// What only the files' side calls: its doorway stands for each.
    const INSIDE: [&str; 7] = [
        ".rescan_ended(",
        ".rescan(",
        ".ingest_paths(",
        ".capture_ahead(",
        ".ingest_changes(",
        ".ingest_files(",
        ".tool_ended_git(",
    ];

    /// What `sessions.rs` still does of the files' side: a thread's first
    /// listing as it's made, until threads are made on the files' side.
    const STILL: [(&str, &str); 1] = [("sessions.rs", "(true, _) => self.rescan(checkout_id).await,")];

    #[test]
    fn the_agents_side_asks_of_a_checkout_only_through_the_doorway() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut reached = Vec::new();
        for module in AGENTS_SIDE {
            let text = std::fs::read_to_string(src.join(module)).expect("a module of this crate");
            // Its own tests may drive a checkout as they like.
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            for (number, line) in code.lines().enumerate() {
                let known = STILL.iter().any(|(file, still)| *file == module && line.trim() == *still);
                if !known && !line.trim_start().starts_with("//") && INSIDE.iter().any(|call| line.contains(call)) {
                    reached.push(format!("{module}:{}: {}", number + 1, line.trim()));
                }
            }
        }
        assert!(reached.is_empty(), "these reach past `files.rs` into a checkout:\n{}", reached.join("\n"));
    }
}
