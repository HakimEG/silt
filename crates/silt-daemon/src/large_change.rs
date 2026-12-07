//! A change too large to record in one turn of the core, as a tool moving
//! a cache of tens of thousands of files makes, is recorded a chunk per
//! turn, so requests, hooks and agents' events are answered meanwhile
//! (#579). While one is, the checkout's later changes queue behind it, in
//! order, and new files of all of them are matched against every file
//! gone, so a move the watcher reported in parts is still a move.

use std::collections::{HashMap, HashSet, VecDeque};

use silt_log::Author;
use silt_store::CheckoutId;
use tracing::warn;

use crate::core::{Changes, Core, CoreError, Event, Planned, RENAME_WAIT, Vanished};

/// Files recorded per turn of the core.
pub(crate) const CHANGE_CHUNK: usize = 1024;

/// A checkout's changes still to record.
pub(crate) struct LargeChange {
    /// Recorded files gone from disk, for new ones to be matched with.
    vanished: Vanished,
    /// The other files to record, each with who changed them.
    batches: VecDeque<(Author, VecDeque<String>)>,
    /// Every path still to record, of both.
    pending: HashSet<String>,
    /// Who made the last change queued.
    author: Author,
    /// Files gone with nothing to match them have had a moment for their
    /// other halves to turn up.
    waited: bool,
    ignores_changed: bool,
}

impl LargeChange {
    fn new(author: Author) -> Self {
        Self {
            vanished: Vanished::new(),
            batches: VecDeque::new(),
            pending: HashSet::new(),
            author,
            waited: false,
            ignores_changed: false,
        }
    }
}

impl Core {
    /// How many files of each checkout's queued changes are still to
    /// record.
    pub(crate) fn large_changes_left(&self) -> impl Iterator<Item = (CheckoutId, usize)> + '_ {
        self.large_changes.iter().map(|(checkout, change)| (*checkout, change.pending.len()))
    }

    /// Whether `changes` wait to be recorded a chunk at a time: they're
    /// many, or the checkout's earlier changes still are. Only a daemon
    /// has later turns to record them in.
    pub(crate) fn queues(&self, checkout: CheckoutId, changes: &Changes) -> bool {
        self.resident && (self.large_changes.contains_key(&checkout) || changes.worklist.len() > CHANGE_CHUNK)
    }

    /// Queues `changes` to record in later turns, as made by whoever made
    /// them now.
    pub(crate) fn queue_change(&mut self, checkout: CheckoutId, changes: Changes) -> Result<(), CoreError> {
        let Changes { worklist, listed, ignores_changed, .. } = changes;
        let pending = self.large_changes.get(&checkout).map(|change| &change.pending);
        let fresh: Vec<String> =
            worklist.into_iter().filter(|path| !pending.is_some_and(|pending| pending.contains(path))).collect();
        let (vanished, rest) = self.vanished_among(checkout, &fresh, &listed)?;
        let author = self.author_for(checkout);
        let started = !self.large_changes.contains_key(&checkout);
        let change = self.large_changes.entry(checkout).or_insert_with(|| LargeChange::new(author.clone()));
        change.pending.extend(fresh);
        for (content, paths) in vanished {
            change.vanished.entry(content).or_default().extend(paths);
        }
        if !rest.is_empty() {
            change.batches.push_back((author.clone(), rest.into()));
        }
        change.author = author;
        change.ignores_changed |= ignores_changed;
        if started {
            let _ = self.events.send(Event::LargeChange { checkout });
        }
        Ok(())
    }

    /// Records the next chunk of the checkout's queued changes, and asks
    /// for another turn while any are left.
    pub(crate) async fn record_large_change(&mut self, checkout: CheckoutId) {
        if self.record_next_chunk(checkout).await {
            let _ = self.events.send(Event::LargeChange { checkout });
        }
    }

    /// Whether there's more to record at once.
    async fn record_next_chunk(&mut self, checkout: CheckoutId) -> bool {
        if !self.checkouts.contains_key(&checkout) {
            self.large_changes.remove(&checkout);
            return false;
        }
        let Some(change) = self.large_changes.get_mut(&checkout) else {
            return false;
        };
        let Some((author, batch)) = change.batches.front_mut() else {
            return self.end_large_change(checkout).await;
        };
        let chunk: Vec<String> = batch.drain(..batch.len().min(CHANGE_CHUNK)).collect();
        let author = author.clone();
        if batch.is_empty() {
            change.batches.pop_front();
        }
        let mut vanished = std::mem::take(&mut change.vanished);
        let before = self.recording_as.replace(author);
        let recorded = self.record_chunk(checkout, &chunk, &mut vanished).await;
        self.recording_as = before;
        let gone = recorded.unwrap_or_else(|error| {
            warn!(%error, %checkout, "could not record part of a large change");
            Vec::new()
        });
        let Some(change) = self.large_changes.get_mut(&checkout) else {
            return false;
        };
        for (content, paths) in std::mem::take(&mut change.vanished) {
            vanished.entry(content).or_default().extend(paths);
        }
        change.vanished = vanished;
        for path in chunk.iter().chain(&gone) {
            change.pending.remove(path);
        }
        true
    }

    /// Records `chunk`, matching its new files with `vanished` as moves.
    /// Returns the files of `vanished` it recorded.
    async fn record_chunk(
        &mut self,
        checkout: CheckoutId,
        chunk: &[String],
        vanished: &mut Vanished,
    ) -> Result<Vec<String>, CoreError> {
        let moves = self.match_moves(checkout, chunk, vanished).await?;
        let moved: HashSet<String> = moves.iter().flat_map(|moved| [moved.from.clone(), moved.to.clone()]).collect();
        let gone: Vec<String> = moves.iter().map(|moved| moved.from.clone()).collect();
        let instead = self.record_moves(checkout, moves).await?;
        let mut worklist: Vec<String> = chunk.iter().filter(|path| !moved.contains(*path)).cloned().chain(instead).collect();
        worklist.sort();
        worklist.dedup();
        self.tally_scan(checkout, &worklist, &HashMap::new()).await?;
        let planned = Planned { worklist, ignores_changed: false, unsettled: HashSet::new() };
        self.ingest_planned(checkout, planned).await?;
        Ok(gone)
    }

    /// Once all but files gone are recorded: those gone with nothing to
    /// match them get a moment for their other halves to turn up, as a
    /// small change's do, then are recorded as deleted, a chunk per turn.
    /// Whether there's more to record at once.
    async fn end_large_change(&mut self, checkout: CheckoutId) -> bool {
        let Some(change) = self.large_changes.get_mut(&checkout) else {
            return false;
        };
        if !change.vanished.is_empty() {
            if !change.waited {
                change.waited = true;
                let events = self.events.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(RENAME_WAIT).await;
                    let _ = events.send(Event::LargeChange { checkout });
                });
                return false;
            }
            let deleted = std::mem::take(&mut change.vanished).into_values().flatten().collect();
            change.batches.push_back((change.author.clone(), deleted));
            return true;
        }
        let Some(change) = self.large_changes.remove(&checkout) else {
            return false;
        };
        if change.ignores_changed
            && let Err(error) = Box::pin(self.rescan(checkout)).await
        {
            warn!(%error, %checkout, "could not compare the checkout after its ignores changed");
        }
        if let Err(error) = self.note_git_since(checkout).await {
            warn!(%error, %checkout, "could not tell whether git made a large change");
        }
        if let Ok(held) = self.checkout(checkout) {
            let family = held.family;
            self.snapshot_if_due(family).await;
        }
        false
    }

    /// Records the checkout's queued changes now, for a caller that needs
    /// all that's on disk recorded. Files gone don't wait for their other
    /// halves. A turn asked for meanwhile finds nothing left.
    pub(crate) async fn finish_large_change(&mut self, checkout: CheckoutId) {
        if let Some(change) = self.large_changes.get_mut(&checkout) {
            change.waited = true;
        }
        while self.large_changes.contains_key(&checkout) {
            Box::pin(self.record_next_chunk(checkout)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use silt_log::Op;
    use silt_store::Store;
    use silt_types::{ActorId, FamilyId, ThreadId};
    use tokio::sync::mpsc;

    use super::*;

    const FILES: usize = CHANGE_CHUNK + 100;

    struct Fixture {
        core: Core,
        inbox: mpsc::UnboundedReceiver<Event>,
        root: PathBuf,
        checkout: CheckoutId,
        family: FamilyId,
        thread: ThreadId,
        _dirs: (tempfile::TempDir, tempfile::TempDir),
    }

    /// A daemon's thread whose checkout holds `FILES` recorded files under
    /// `cache/`.
    async fn recorded_cache() -> Fixture {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        let root = repo.path().to_owned();
        let status = std::process::Command::new("git").args(["init", "-q"]).current_dir(&root).status().expect("git runs");
        assert!(status.success());
        std::fs::create_dir(root.join("cache")).expect("creates");
        for n in 0..FILES {
            std::fs::write(root.join(format!("cache/{n:05}")), format!("blob {n}\n")).expect("writes");
        }
        let store = Store::open(data.path()).await.expect("opens");
        let (events, mut inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let created = core.create_thread(&root, false, false, None).await.expect("lists");
        while let Ok(event) = inbox.try_recv() {
            if let Event::FirstCapture { checkout } = event {
                core.capture_first(checkout).await;
            }
        }
        let root = core.checkout(created.checkout_id).expect("held").record.path.clone();
        let recorded = core.checkout(created.checkout_id).expect("held").bridge.entries();
        assert!(recorded.get("cache/00000").is_some_and(|entry| entry.hash.is_some()), "read, so a move is recognised");
        core.resident = true;
        Fixture {
            core,
            inbox,
            root,
            checkout: created.checkout_id,
            family: created.family,
            thread: created.thread,
            _dirs: (data, repo),
        }
    }

    impl Fixture {
        fn log_len(&self) -> usize {
            self.core.families.get(&self.family).expect("held").log().len()
        }

        /// Runs the turns the queued change asks for until it's recorded,
        /// returning how many it took.
        async fn record_queued(&mut self) -> usize {
            let mut turns = 0;
            while self.core.large_changes.contains_key(&self.checkout) {
                let event = tokio::time::timeout(Duration::from_secs(10), self.inbox.recv()).await.expect("asks for a turn");
                if let Some(Event::LargeChange { checkout }) = event {
                    self.core.record_large_change(checkout).await;
                    turns += 1;
                }
            }
            turns
        }

        /// The ops recorded since the log was `before` long, by kind.
        fn ops_since(&self, before: usize) -> HashMap<&'static str, usize> {
            let mut kinds = HashMap::new();
            for delta in &self.core.families.get(&self.family).expect("held").log()[before..] {
                let kind = match delta.op {
                    Op::Create { .. } => "create",
                    Op::Move { .. } => "move",
                    Op::Delete { .. } => "delete",
                    _ => continue,
                };
                *kinds.entry(kind).or_default() += 1;
            }
            kinds
        }

        fn paths_under(&self, dir: &str) -> usize {
            let family = self.core.families.get(&self.family).expect("held");
            family.thread_view(self.thread).paths().keys().filter(|path| path.starts_with(&format!("{dir}/"))).count()
        }
    }

    fn move_cache(root: &Path) {
        std::fs::rename(root.join("cache"), root.join("cache-backup")).expect("moves");
    }

    /// Each file moved, into the one directory created for them.
    fn moved() -> HashMap<&'static str, usize> {
        HashMap::from([("move", FILES), ("create", 1)])
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_large_move_is_recorded_as_moves_a_chunk_per_turn() {
        let mut fixture = recorded_cache().await;
        let before = fixture.log_len();
        move_cache(&fixture.root);

        let root = fixture.root.clone();
        fixture.core.ingest_changes(fixture.checkout, vec![root]).await.expect("queues");
        assert!(fixture.core.large_changes.contains_key(&fixture.checkout));
        assert_eq!(fixture.log_len(), before, "nothing is recorded in the turn that noticed it");

        let turns = fixture.record_queued().await;
        assert!(turns > 1, "{turns} turns");
        assert_eq!(fixture.ops_since(before), moved());
        assert_eq!((fixture.paths_under("cache"), fixture.paths_under("cache-backup")), (0, FILES));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_large_move_reported_in_halves_is_still_moves() {
        let mut fixture = recorded_cache().await;
        let before = fixture.log_len();
        move_cache(&fixture.root);

        let (checkout, root) = (fixture.checkout, fixture.root.clone());
        let half = |dir: &str| (0..FILES).map(|n| root.join(format!("{dir}/{n:05}"))).collect::<Vec<_>>();
        fixture.core.ingest_changes(checkout, half("cache")).await.expect("queues the files gone");
        fixture.core.ingest_changes(checkout, half("cache-backup")).await.expect("queues the new files behind them");

        fixture.record_queued().await;
        assert_eq!(fixture.ops_since(before), moved());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn files_gone_for_good_are_deleted_after_a_moment() {
        let mut fixture = recorded_cache().await;
        let before = fixture.log_len();
        std::fs::remove_dir_all(fixture.root.join("cache")).expect("removes");

        let root = fixture.root.clone();
        fixture.core.ingest_changes(fixture.checkout, vec![root]).await.expect("queues");
        fixture.record_queued().await;
        assert_eq!(fixture.ops_since(before), HashMap::from([("delete", FILES)]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn taking_in_paths_records_what_is_queued_first() {
        let mut fixture = recorded_cache().await;
        let before = fixture.log_len();
        move_cache(&fixture.root);

        let root = fixture.root.clone();
        fixture.core.ingest_changes(fixture.checkout, vec![root.clone()]).await.expect("queues");
        fixture.core.ingest_paths(fixture.checkout, vec![root]).await.expect("records");
        assert!(!fixture.core.large_changes.contains_key(&fixture.checkout));
        assert_eq!(fixture.ops_since(before), moved());
    }
}
