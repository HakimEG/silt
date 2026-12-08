use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use silt_crdt::InodeId;
use silt_log::{Applied, Base, ConvOp, Delta, FileView, LogError, Op};
use silt_proto::{Listing, ThreadInfo};
use silt_store::{CheckoutId, SearchRow, Store, SyncState, ThreadRecord};
use silt_sync::{ClientSync, Effect, Outcome};
use silt_types::{BlobHash, DeltaId, FamilyId, ThreadId};
use tracing::warn;

use crate::core::{Core, CoreError, Event, RepoBases, touched_inode};
use crate::families::Families;
use crate::homes::Home;
use crate::remote::{Remote, RemoteError};

const LISTING_INTERVAL: Duration = Duration::from_secs(3);
const PULL_WAIT: Duration = Duration::from_secs(20);
/// How long a family first waits before pulling a delta again that
/// couldn't apply yet, or whose taking in failed: often a moment's trouble,
/// such as a busy store. Each time again in a row doubles it, up to
/// `PULL_RETRY_MAX`.
const PULL_RETRY: Duration = Duration::from_secs(1);
const PULL_RETRY_MAX: Duration = Duration::from_secs(30);

/// The family's deltas from `from` on: what came since the log was read
/// whole needn't read it again (ADR 0117).
pub(crate) fn log_since_in(families: &Families, family: FamilyId, from: usize) -> &[Delta] {
    if let Some(held) = families.get(&family) {
        return held.log_since(from).unwrap_or_else(|| held.log().get(from..).unwrap_or_default());
    }
    families.raw(&family).and_then(|deltas| deltas.get(from..)).unwrap_or_default()
}

pub(crate) fn log_of(families: &Families, family: FamilyId) -> &[Delta] {
    match families.get(&family) {
        Some(family) => family.log(),
        None => families.raw(&family).map_or(&[], Vec::as_slice),
    }
}

impl Core {
    /// Every delta of the family in local order, projected or not.
    pub(crate) fn local_log(&self, family: FamilyId) -> &[Delta] {
        log_of(&self.families, family)
    }

    /// How long [`Self::local_log`] is, without reading what a snapshot covers.
    pub(crate) fn local_log_len(&self, family: FamilyId) -> usize {
        if let Some(held) = self.families.loaded(&family) {
            return held.log_len();
        }
        if let Some(digest) = self.digested(family) {
            return digest.log_len;
        }
        match self.families.get(&family) {
            Some(family) => family.log_len(),
            None => self.families.raw(&family).map_or(0, Vec::len),
        }
    }

    /// Starts sending the large files waiting since their deltas went, unless
    /// that's under way or failed a short while ago (ADR 0121).
    fn drive_deferred_uploads(&mut self) {
        use std::sync::atomic::Ordering;
        let failed_lately = self.deferred.failed.lock().expect("lock").is_some_and(|at| at.elapsed() < DEFERRED_RETRY);
        if self.deferred.running.load(Ordering::Acquire) || failed_lately || self.data_dir.join(HOLD_UPLOADS).exists() {
            return;
        }
        let waiting: Vec<(BlobHash, FamilyId, Remote)> = self
            .store
            .blobs()
            .deferred_uploads()
            .unwrap_or_default()
            .into_iter()
            .filter(|(hash, _)| !self.deferred.awaiting_push.values().any(|(_, held)| held.contains(hash)))
            .filter_map(|(hash, family)| {
                let family = family.parse().ok()?;
                Some((hash, family, self.remote_of(family)?.clone()))
            })
            .collect();
        if waiting.is_empty() {
            return;
        }
        self.deferred.running.store(true, Ordering::Release);
        let (store, running, failed) = (self.store.clone(), self.deferred.running.clone(), self.deferred.failed.clone());
        tokio::spawn(async move {
            let outcome = upload_deferred(&store, waiting).await;
            if let Err(error) = &outcome {
                warn!(%error, "large files wait for the next try");
            }
            *failed.lock().expect("lock") = outcome.err().map(|_| Instant::now());
            running.store(false, Ordering::Release);
        });
    }

    pub(crate) fn family_ids(&self) -> Vec<FamilyId> {
        self.families.ids()
    }

    /// Starts any push, pull or listing that is due.
    pub(crate) fn drive_sync(&mut self) {
        if self.remotes.is_empty() {
            return;
        }
        self.drive_thread_states();
        self.drive_deferred_uploads();
        self.drive_blob_fetches();
        for remote in self.remotes.clone() {
            let server = remote.config.url.clone();
            if self.last_listings.get(&server).is_none_or(|last| last.elapsed() >= LISTING_INTERVAL) {
                let requested = Instant::now();
                self.last_listings.insert(server.clone(), requested);
                let events = self.events.clone();
                let bound = self.binds_an_org(&server);
                tokio::spawn(async move {
                    let listing = remote.listing().await.map_err(|error| error.to_string());
                    let _ = events.send(Event::Listed { server: server.clone(), listing, requested });
                    // The policies of orgs a workspace is bound to, with each listing (ADR 0065).
                    if bound && let Ok(orgs) = remote.orgs().await {
                        let policies = orgs.orgs.into_iter().map(|org| (org.name, org.policy)).collect();
                        let _ = events.send(Event::OrgPolicies { server, policies });
                    }
                });
            }
        }
        for family in self.family_ids() {
            let Some(remote) = self.remote_of(family).cloned() else {
                continue;
            };
            if let Some(batch) = self.next_push(family) {
                let (events, remote, store, uploaded) =
                    (self.events.clone(), remote.clone(), self.store.clone(), self.uploaded.clone());
                tokio::spawn(async move {
                    let _ = events.send(send_push(&remote, &store, &uploaded, batch).await.into());
                });
            }
            if self.pull_paused.get(&family).is_some_and(|(until, _)| Instant::now() < *until) {
                continue;
            }
            let sync = self.syncs.get_mut(&family).expect("inserted above");
            if let Some(pull) = sync.next_pull() {
                let (events, remote, epoch) = (self.events.clone(), remote.clone(), self.sync_epoch(family));
                tokio::spawn(async move {
                    let (generation, outcome, error) = remote.pull(family, pull.after, pull.last, PULL_WAIT).await;
                    let _ = events.send(Event::Pulled {
                        family,
                        epoch,
                        generation,
                        outcome,
                        error: error.map(|error| error.to_string()),
                    });
                });
            }
        }
    }

    /// The family's next deltas to push, redacted, unless a push is in
    /// flight or there is nothing to push.
    pub(crate) fn next_push(&mut self, family: FamilyId) -> Option<PushBatch> {
        // Read without loading a family not held, which has nothing to push
        // unless it was let go of before a server was set up for it.
        let len = self.local_log_len(family) as u64;
        if self.syncs.get(&family).is_some_and(|sync| sync.pushed() >= len) {
            return None;
        }
        let pushed = self.syncs.get(&family).map_or(0, ClientSync::pushed);
        let pending = log_since_in(&self.families, family, usize::try_from(pushed).unwrap_or(usize::MAX));
        let at = |position: u64| usize::try_from(position - pushed).unwrap_or(usize::MAX);
        let push =
            self.syncs.entry(family).or_default().next_push(len, |position| silt_log::stored_len(&pending[at(position)]))?;
        let mut found = Vec::new();
        let deltas: Vec<Delta> = pending[at(push.from)..at(push.to)]
            .iter()
            .map(|delta| {
                let redacted = self.redactor.redact_delta(delta);
                found.extend(redacted.found);
                redacted.delta
            })
            .collect();
        self.learn_secrets(found);
        let Referenced { before: blobs, after: deferred, held } = referenced_blobs(&deltas, self.store.blobs());
        let epoch = self.sync_epoch(family);
        self.deferred.awaiting_push.insert(family, (epoch, deferred.clone()));
        Some(PushBatch { family, epoch, blobs, deferred, held, deltas })
    }

    /// Starts the family's sync over from `sync`. Answers to requests sent
    /// under the old state are ignored when they come.
    pub(crate) fn replace_sync(&mut self, family: FamilyId, sync: ClientSync) {
        *self.sync_epochs.entry(family).or_default() += 1;
        // The push in flight is answered under the old epoch and ignored.
        self.deferred.awaiting_push.remove(&family);
        self.syncs.insert(family, sync);
    }

    fn sync_epoch(&self, family: FamilyId) -> u64 {
        self.sync_epochs.get(&family).copied().unwrap_or_default()
    }

    pub(crate) async fn pushed(
        &mut self,
        family: FamilyId,
        epoch: u64,
        generation: Option<u64>,
        outcome: Outcome,
        error: Option<String>,
    ) {
        if self.deferred.awaiting_push.get(&family).is_some_and(|(held, _)| *held == epoch) {
            self.deferred.awaiting_push.remove(&family);
        }
        if epoch != self.sync_epoch(family) {
            return;
        }
        self.note_family_error(family, error);
        let effects = self.syncs.entry(family).or_default().on_push(generation, outcome);
        self.handle_effects(family, effects).await;
        self.save_sync(family).await;
        self.drive_deferred_uploads();
    }

    pub(crate) async fn pulled(
        &mut self,
        family: FamilyId,
        epoch: u64,
        generation: Option<u64>,
        outcome: Outcome,
        error: Option<String>,
    ) {
        if epoch != self.sync_epoch(family) {
            return;
        }
        self.note_family_error(family, error);
        let effects = self.syncs.entry(family).or_default().on_pull(generation, outcome);
        self.handle_effects(family, effects).await;
        self.save_sync(family).await;
        self.drive_sync();
    }

    fn note_family_error(&mut self, family: FamilyId, error: Option<String>) {
        if let Some(server) = self.remote_of(family).map(|remote| remote.config.url.clone()) {
            self.note_sync_error(&server, error);
        }
    }

    fn note_sync_error(&mut self, server: &str, error: Option<String>) {
        match error {
            Some(error) => {
                if self.sync_errors.get(server) != Some(&error) {
                    warn!(%error, server, "sync failed");
                }
                self.sync_errors.insert(server.to_owned(), error);
            }
            None => {
                self.sync_errors.remove(server);
            }
        }
    }

    async fn handle_effects(&mut self, family: FamilyId, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Apply { after, deltas } => {
                    let positions: Vec<(u64, DeltaId)> = deltas.iter().map(|(seq, delta)| (*seq, delta.span.first())).collect();
                    let stopped = match self.apply_remote(family, deltas.into_iter().map(|(_, delta)| delta).collect()).await {
                        Ok(stopped) => stopped,
                        Err(error) => {
                            warn!(%error, %family, "could not take in deltas from the server; pulling them again shortly");
                            Some(0)
                        }
                    };
                    // Coming back to the delta that couldn't apply, after a
                    // pause rather than in a loop.
                    if let Some(index) = stopped {
                        let (seq, last) =
                            index.checked_sub(1).map_or(after, |previous| (positions[previous].0, Some(positions[previous].1)));
                        self.syncs.entry(family).or_default().rewind_pull(seq, last);
                        let wait = self.pull_paused.get(&family).map_or(PULL_RETRY, |(_, wait)| (*wait * 2).min(PULL_RETRY_MAX));
                        self.pull_paused.insert(family, (Instant::now() + wait, wait));
                    } else {
                        self.pull_paused.remove(&family);
                    }
                }
                Effect::Diverged(id) => {
                    warn!(%id, %family, "a delta collides with a different one on the server; recovering");
                    if let Err(error) = self.recover_diverged(family).await {
                        warn!(%error, %family, "could not recover; the family no longer syncs from here");
                    }
                }
            }
        }
    }

    pub(crate) async fn save_sync(&self, family: FamilyId) {
        let Some(sync) = self.syncs.get(&family) else {
            return;
        };
        // A family listed before any of it is stored here has nowhere to keep
        // its progress yet; it is saved with the first deltas pulled.
        if !self.families.knows(&family) {
            return;
        }
        let state = SyncState {
            generation: sync.generation(),
            pushed: sync.pushed(),
            pulled: sync.pulled(),
            last_pulled: sync.last_pulled(),
            view: sync.view(),
        };
        if let Err(error) = self.store.set_sync_state(family, &state).await {
            warn!(?error, "could not save sync progress");
        }
    }

    /// Applies deltas fetched outside the sync loop, deduplicating against
    /// what is already here.
    /// Applies deltas pulled outside the background sync, returning where
    /// they stopped as [`Self::apply_remote`] does.
    /// What search finds of `deltas`: the entries of their agents' lines.
    pub(crate) fn search_rows(&mut self, deltas: &[Delta]) -> Vec<SearchRow> {
        let mut rows = Vec::new();
        for delta in deltas {
            if let Op::Conv(ConvOp::Native { .. }) = &delta.op {
                for entry in crate::transcripts::all_entries(&mut self.index_transcripts, delta) {
                    if let Some(body) = entry.searchable_text().filter(|text| !text.trim().is_empty()) {
                        rows.push(SearchRow {
                            thread: delta.thread,
                            delta: delta.span.first(),
                            kind: entry.kind().to_owned(),
                            body,
                        });
                    }
                }
            }
        }
        rows
    }

    pub(crate) async fn apply_pulled(&mut self, family: FamilyId, deltas: Vec<Delta>) -> Result<Option<usize>, CoreError> {
        self.apply_remote(family, deltas).await
    }

    /// Applies deltas from the server and brings checkouts up to date.
    /// Deltas come from other people (ADR 0016): one that can't apply here is
    /// skipped, and so are its descendants, rather than stopping the family's
    /// sync. A delta that needs a git blob this clone lacks stops the batch;
    /// its index is returned so the pull can come back to it.
    async fn apply_remote(&mut self, family_id: FamilyId, deltas: Vec<Delta>) -> Result<Option<usize>, CoreError> {
        let at = self.local_log_len(family_id) as u64;
        let mut fresh = Vec::new();
        let mut stopped = None;
        let mut heads_before = HashMap::new();
        if self.families.contains_key(&family_id) {
            let repo = self.family_repo(family_id)?;
            for checkout in self.checkouts.values().filter(|checkout| checkout.family == family_id) {
                heads_before.insert(checkout.record.thread, self.families[&family_id].thread_head(checkout.record.thread));
            }
            let mut index = 0;
            while let Some(delta) = deltas.get(index) {
                let family = self.families.get_mut(&family_id).expect("checked above");
                match family.apply(delta.clone(), &mut RepoBases::new(&repo, self.store.blobs())) {
                    Ok(Applied::New) => fresh.push(delta.clone()),
                    Ok(Applied::AlreadyKnown) => {}
                    // A text base is fetched as any blob is, then the delta is tried again (ADR 0146).
                    Err(LogError::MissingBase(Base::Blob(hash))) if !self.store.blobs().contains(hash) => {
                        if let Err(error) = self.blob(family_id, hash).await {
                            warn!(%error, %hash, family = %family_id, "a delta from the server needs a text base that couldn't be fetched");
                            stopped = Some(index);
                            break;
                        }
                        continue;
                    }
                    Err(LogError::MissingBase(base)) => {
                        warn!(%base, family = %family_id, "a delta from the server needs a base this machine doesn't have yet");
                        stopped = Some(index);
                        break;
                    }
                    Err(error) => {
                        let op: String = format!("{:?}", delta.op).chars().take(60).collect();
                        warn!(%error, id = %delta.span.first(), thread = %delta.thread, op, "skipping a delta from the server that can't apply here");
                    }
                }
                index += 1;
            }
        } else {
            let raw = self.families.raw_entry(family_id);
            let known: HashSet<DeltaId> = raw.iter().map(|delta| delta.span.first()).collect();
            for delta in deltas {
                if let Err(error) = delta.check_shape() {
                    warn!(%error, id = %delta.span.first(), "skipping a malformed delta from the server");
                    continue;
                }
                if !known.contains(&delta.span.first()) {
                    raw.push(delta.clone());
                    fresh.push(delta);
                }
            }
        }
        if fresh.is_empty() {
            return Ok(stopped);
        }
        // Their search rows take as long again to write, and come after.
        self.persist_unindexed(family_id, &fresh).await?;
        // Others' work is what the server notifies people of.
        self.announce(crate::protocol::BusEvent::Inbox);
        self.syncs.entry(family_id).or_default().appended_from_server(at, fresh.len() as u64);
        if self.families.contains_key(&family_id) {
            // With two sides, the files' side does these as it takes the
            // deltas in.
            if self.is_files() {
                self.lease_changes(&fresh, &heads_before).await?;
                self.update_checkouts(family_id, &fresh).await?;
            }
            self.announce_requests(family_id, &fresh).await;
        }
        Ok(stopped)
    }

    /// Tells the agent of a thread here about merge requests opened on it
    /// elsewhere, and about changes asked of its own, on its next prompt.
    async fn announce_requests(&self, family_id: FamilyId, deltas: &[Delta]) {
        let runs_here = |thread: ThreadId| self.sessions.iter().any(|session| session.record.thread == thread);
        for delta in deltas {
            match &delta.op {
                Op::Mr(silt_log::MrOp::Opened { target, title, .. }) if runs_here(*target) => {
                    self.notify(
                        *target,
                        format!(
                            "A merge request \"{title}\" was opened on this thread from fork {}. The user can review it with `silt mr show` and `silt mr approve` or `silt mr decline`.",
                            delta.thread
                        ),
                    )
                    .await;
                }
                Op::Mr(silt_log::MrOp::ChangesRequested { mr, reason }) => {
                    let request = self.families.get(&family_id).and_then(|family| {
                        family.merge_requests().into_iter().find(|request| request.id == *mr && runs_here(request.fork))
                    });
                    if let Some(request) = request {
                        self.notify(request.fork, crate::forks::changes_requested_notice(&request.title, reason)).await;
                    }
                }
                _ => {}
            }
        }
    }

    /// Writes deltas made elsewhere into this family's checkouts.
    pub(crate) async fn update_checkouts(&mut self, family_id: FamilyId, deltas: &[Delta]) -> Result<(), CoreError> {
        self.files_side()?;
        let ids: Vec<CheckoutId> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.family == family_id).map(|(id, _)| *id).collect();
        for id in ids {
            let checkout = &self.checkouts[&id];
            // A merge into this checkout's thread brings in the other
            // thread's changes without touching any file itself.
            let merged = deltas.iter().any(|delta| {
                delta.thread == checkout.record.thread && matches!(delta.op, Op::Merge { .. }) && !checkout.bridge.is_own(delta)
            });
            let inodes: Vec<InodeId> = if merged {
                self.families[&family_id].tree().inodes()
            } else {
                deltas.iter().filter(|delta| !checkout.bridge.is_own(delta)).filter_map(touched_inode).collect()
            };
            let thread = checkout.record.thread;
            self.fetch_bases_of(family_id, thread, &inodes).await;
            let checkout = &self.checkouts[&id];
            let actions = checkout.bridge.reconcile(
                &self.families[&family_id],
                &mut RepoBases::new(&checkout.repo, self.store.blobs()),
                inodes,
            );
            let again = self.perform(id, actions).await?;
            self.ingest_changed_meanwhile(id, again).await?;
        }
        Ok(())
    }

    /// Fetches the text bases of `inodes` in `thread` that this machine
    /// lacks, so the checkout writes them through git's filters at once. One
    /// that can't be fetched now waits, parked, and is retried (ADR 0146).
    pub(crate) async fn fetch_bases_of(&mut self, family_id: FamilyId, thread: ThreadId, inodes: &[InodeId]) {
        let Some(family) = self.families.get(&family_id) else {
            return;
        };
        let view = family.thread_view(thread);
        let mut missing: Vec<BlobHash> = inodes
            .iter()
            .filter_map(|inode| match view.file(*inode) {
                Some(FileView::TextBlob(hash)) if !self.store.blobs().contains(hash) => Some(hash),
                _ => None,
            })
            .collect();
        missing.sort_unstable_by_key(|hash| hash.0);
        missing.dedup();
        for hash in missing {
            if let Err(error) = self.blob(family_id, hash).await {
                warn!(%error, %hash, family = %family_id, "a file's text base couldn't be fetched yet; trying again shortly");
            }
        }
    }

    /// A repository to read the family's git blobs from.
    pub(crate) fn family_repo(&self, family: FamilyId) -> Result<silt_git::Repo, CoreError> {
        self.checkouts
            .values()
            .filter(|checkout| checkout.family == family)
            .map(|checkout| checkout.record.path.clone())
            .chain(
                self.threads
                    .values()
                    .filter(|thread| thread.family == family && !thread.repo_root.as_os_str().is_empty())
                    .map(|thread| thread.repo_root.clone()),
            )
            .find_map(|path| silt_git::Repo::discover(&path).ok())
            .ok_or_else(|| CoreError::Invalid(format!("no local clone for family {family}")))
    }

    /// Every repository here holding the family's git objects: the person's
    /// clones first, as only they follow the remote's branches, then the
    /// thread checkouts made from them.
    pub(crate) fn family_repos(&self, family: FamilyId) -> Vec<silt_git::Repo> {
        let threads = self.threads.values().filter(|thread| thread.family == family);
        let clones = threads.clone().filter_map(|thread| self.clones.get(&thread.repo).cloned());
        let roots = threads.filter(|thread| !thread.repo_root.as_os_str().is_empty()).map(|thread| thread.repo_root.clone());
        let checkouts =
            self.checkouts.values().filter(|checkout| checkout.family == family).map(|checkout| checkout.record.path.clone());
        let mut seen = std::collections::HashSet::new();
        clones
            .chain(roots)
            .chain(checkouts)
            .filter_map(|path| silt_git::Repo::discover(&path).ok())
            .filter(|repo| seen.insert(repo.root().to_owned()))
            .collect()
    }

    /// Takes in the listing of the server at `server`, which speaks only for
    /// the families whose home it is (ADR 0032).
    pub(crate) async fn listed(&mut self, server: &str, listing: Result<Listing, String>, requested: Instant) {
        let listing = match listing {
            Ok(listing) => listing,
            Err(error) => {
                self.note_sync_error(server, Some(error));
                return;
            }
        };
        // A store waiting on this server's listing is looked at again now.
        if self.listed_from.insert(server.to_owned()) {
            self.wake_memory_threads();
        }
        let home = Home::Server(server.to_owned());
        for family in listing.families.iter().map(|family| family.id).chain(listing.threads.iter().map(|info| info.family)) {
            if let Err(error) = self.settle_home(family, home.clone()).await {
                warn!(%error, "could not record where a family syncs");
            }
        }
        let deleted: Vec<ThreadId> = listing.deleted.iter().copied().filter(|thread| self.homed_at(*thread, server)).collect();
        let purged: Vec<ThreadId> = listing.purged.iter().copied().filter(|thread| self.homed_at(*thread, server)).collect();
        let own: Vec<_> = listing
            .families
            .iter()
            .filter(|family| self.remote_of(family.id).is_some_and(|remote| remote.config.url == server))
            .collect();
        for family in own {
            let sync = self.syncs.entry(family.id).or_default();
            let before = sync.view();
            if sync.observe_view(family.view) {
                tracing::info!(family = %family.id, "what this user may see changed; reading the family again");
            }
            if before != family.view {
                self.save_sync(family.id).await;
            }
        }
        let before = self.heard().then(|| self.listed_state());
        let remote_threads: HashSet<_> = listing.threads.iter().map(|thread| thread.id).collect();
        self.follow_trash(&deleted, &purged, &remote_threads, requested).await;
        let mut visibility: HashMap<ThreadId, silt_proto::Visibility> = self
            .visibility
            .iter()
            .filter(|(thread, _)| !self.homed_at(**thread, server))
            .map(|(thread, seen)| (*thread, seen.clone()))
            .collect();
        visibility.extend(listing.visibility);
        if visibility != self.visibility {
            self.visibility = visibility;
            self.announce(crate::protocol::BusEvent::Threads);
        }
        self.take_running_elsewhere(server, listing.running);
        self.take_machines(listing.devices, listing.made_on);
        for info in listing.threads {
            self.collaborators.insert(info.id, info.collaborators.clone());
            if let Some(known) = self.threads.get(&info.id) {
                // A chat another machine made a project of (ADR 0059).
                if silt_types::is_chat(&known.repo) && !silt_types::is_chat(&info.repo) && !info.repo.is_empty() {
                    let moved = vec![info.id];
                    let root = known.repo_root.clone();
                    if let Err(error) = self.store.move_threads(&moved, silt_types::CHATS, &info.repo, &root).await {
                        warn!(%error, "could not move a chat into its project");
                    } else {
                        self.threads.get_mut(&info.id).expect("known").repo = info.repo.clone();
                        self.announce(crate::protocol::BusEvent::Threads);
                    }
                }
                let known = &self.threads[&info.id];
                if known.owner != info.owner && !info.owner.is_empty() {
                    let updated = ThreadRecord { owner: info.owner.clone(), ..known.clone() };
                    if let Err(error) = self.store.create_thread(&updated).await {
                        warn!(%error, "could not record a thread's owner");
                    }
                    self.threads.insert(info.id, updated);
                }
                continue;
            }
            let record = ThreadRecord {
                id: info.id,
                family: info.family,
                repo_root: Default::default(),
                repo: info.repo,
                created_ms: info.created_ms,
                owner: info.owner,
            };
            if let Err(error) = self.store.create_thread(&record).await {
                warn!(%error, "could not record a thread from the server");
                continue;
            }
            if !self.families.knows(&info.family) {
                self.families.raw_entry(info.family);
            }
            // Another machine's memory thread, which a store here may need
            // to move to.
            if silt_types::is_memory(&record.repo) {
                self.wake_memory_threads();
            }
            self.threads.insert(info.id, record);
        }
        if before.is_some_and(|before| self.listed_state() != before) {
            self.announce(crate::protocol::BusEvent::Threads);
        }
        let unregistered: Vec<ThreadRecord> = self
            .threads
            .values()
            .filter(|thread| {
                self.homed_at(thread.id, server) && !remote_threads.contains(&thread.id) && !self.deleted.contains(&thread.id)
            })
            .cloned()
            .collect();
        for thread in unregistered {
            self.register_thread(&thread);
        }
    }

    /// What the server's listing tells this daemon, to see whether one
    /// changed it.
    fn listed_state(&self) -> Vec<(ThreadId, String, Vec<String>, bool)> {
        let mut state: Vec<_> = self
            .threads
            .values()
            .map(|thread| {
                let collaborators = self.collaborators.get(&thread.id).cloned().unwrap_or_default();
                (thread.id, thread.owner.clone(), collaborators, self.deleted.contains(&thread.id))
            })
            .collect();
        state.sort();
        state
    }

    pub(crate) fn register_thread(&self, thread: &ThreadRecord) {
        let Some(remote) = self.remote_of(thread.family).cloned() else {
            return;
        };
        let info = thread_info(thread);
        let origin = origin_url(thread);
        tokio::spawn(async move {
            if let Err(error) = remote.register_thread(&info, None, origin).await {
                warn!(%error, "could not register a thread with the server");
            }
        });
    }

    /// Registers the thread and waits for the server, for when the next step
    /// needs the server to know it.
    pub(crate) async fn register_thread_now(&self, thread: ThreadId) -> Result<(), CoreError> {
        self.register_now(thread, None).await
    }

    /// [`Self::register_thread_now`] for a thread that recovers `of`'s work
    /// here, so its person hears of it (ADR 0028).
    pub(crate) async fn register_recovery(&self, thread: ThreadId, of: ThreadId) -> Result<(), CoreError> {
        self.register_now(thread, Some(of)).await
    }

    async fn register_now(&self, thread: ThreadId, recovery_of: Option<ThreadId>) -> Result<(), CoreError> {
        let Some(remote) = self.remote_for(thread) else {
            return Ok(());
        };
        let record = &self.threads[&thread];
        let body = silt_proto::RegisterThread {
            thread: thread_info(record),
            visibility: None,
            origin_url: origin_url(record),
            recovery_of,
        };
        remote.register(body).await.map_err(|source| CoreError::Server { doing: "register the thread", source })
    }

    /// A blob of the family's, fetched from its home server when not stored
    /// locally; no other server hears of it. A large one is streamed into
    /// the store first rather than fetched into memory.
    pub(crate) async fn blob(&self, family: FamilyId, hash: BlobHash) -> Result<Vec<u8>, CoreError> {
        if let Ok(bytes) = self.store.blobs().get(hash).await {
            return Ok(bytes);
        }
        let remote = self.remote_of(family).ok_or_else(|| CoreError::Invalid(format!("blob {hash} is missing")))?;
        let fetching = |source| CoreError::Server { doing: "fetch a file", source };
        let state = remote.blob_state(hash).await.map_err(fetching)?;
        note_if_not_kept(&self.store, hash, &state);
        let fetched = Fetched { family, hash, told: &self.fetches.told };
        if state.stored && state.size.is_some_and(|size| size > silt_proto::BLOB_CHUNK) {
            fetch_blob(remote, &self.store, &self.data_dir.join(DOWNLOADS), fetched).await.map_err(fetching)?;
            return Ok(self.store.blobs().get(hash).await?);
        }
        let bytes = remote.get_blob(hash).await.map_err(fetching)?;
        self.store.blobs().put(&bytes).await?;
        acknowledge(&self.store, family, hash).await;
        Ok(bytes)
    }

    /// Whether a checkout write finds blob `hash` here: stored, or fetched
    /// now when the server has it whole and it's small. `false` when it's
    /// large or not on the server yet; the write then waits for it
    /// ([`Self::wait_for_blob`]).
    pub(crate) async fn local_blob(&self, family: FamilyId, hash: BlobHash) -> Result<bool, CoreError> {
        if self.store.blobs().contains(hash) {
            return Ok(true);
        }
        let remote = self.remote_of(family).ok_or_else(|| CoreError::Invalid(format!("blob {hash} is missing")))?;
        let state = match remote.blob_state(hash).await {
            Ok(state) => state,
            Err(error) => {
                warn!(%hash, %error, "could not ask the server for a file; trying again shortly");
                self.fetches.tell(hash, Err(error.to_string()));
                return Ok(false);
            }
        };
        self.fetches.tell(hash, Ok(state.clone()));
        note_if_not_kept(&self.store, hash, &state);
        if !state.stored || state.size.is_none_or(|size| size > silt_proto::BLOB_CHUNK) {
            return Ok(false);
        }
        let bytes = remote.get_blob(hash).await.map_err(|source| CoreError::Server { doing: "fetch a file", source })?;
        self.store.blobs().put(&bytes).await?;
        acknowledge(&self.store, family, hash).await;
        Ok(self.store.blobs().contains(hash))
    }

    /// Notes that a checkout's file waits for blob `hash`, and starts
    /// fetching it. Until it arrives the file stays as it is on disk. The
    /// store keeps the note, so a restart still writes it (#339).
    pub(crate) async fn wait_for_blob(
        &mut self,
        family: FamilyId,
        hash: BlobHash,
        checkout: CheckoutId,
        inode: InodeId,
        force: bool,
    ) -> Result<(), CoreError> {
        self.store.park_write(checkout, inode.0, hash, force).await?;
        self.park(family, hash, Parked { checkout, inode, force });
        // Named again, so the server's answer may have changed.
        self.fetches.named_again(hash);
        self.drive_blob_fetches();
        Ok(())
    }

    fn park(&mut self, family: FamilyId, hash: BlobHash, write: Parked) {
        let (_, parked) = self.fetches.waiting.entry(hash).or_insert_with(|| (family, Vec::new()));
        if !parked.contains(&write) {
            parked.push(write);
        }
    }

    /// Takes on the writes the store says wait for a blob, which an earlier
    /// daemon, or a hook capturing without one, parked.
    pub(crate) async fn take_parked_writes(&mut self) -> Result<(), CoreError> {
        for write in self.store.parked_writes().await? {
            let Some(checkout) = self.checkouts.get(&write.checkout) else {
                continue;
            };
            // Parked while it's written off the core, not waiting.
            if self.writing.has(write.checkout, InodeId(write.inode)) {
                continue;
            }
            let parked = Parked { checkout: write.checkout, inode: InodeId(write.inode), force: write.force };
            self.park(checkout.family, write.blob, parked);
        }
        Ok(())
    }

    /// Starts fetching each blob a write waits for, off the core, unless it's
    /// being fetched or was tried a moment ago.
    pub(crate) fn drive_blob_fetches(&mut self) {
        // No one has it, so asking again finds nothing (ADR 0146).
        let due = self.fetches.due(Instant::now(), |hash| self.store.blobs().not_kept(hash).is_some());
        for (hash, family) in due {
            let Some(remote) = self.remote_of(family).cloned() else {
                continue;
            };
            self.fetches.started(hash);
            let (events, store, downloads) = (self.events.clone(), self.store.clone(), self.data_dir.join(DOWNLOADS));
            let told = self.fetches.told.clone();
            tokio::spawn(async move {
                let fetched = Fetched { family, hash, told: &told };
                let result = fetch_blob(&remote, &store, &downloads, fetched).await.map_err(|error| {
                    let error = error.to_string();
                    told.lock().expect("never poisoned").insert(hash, Err(error.clone()));
                    error
                });
                let _ = events.send(Event::BlobFetched { hash, result });
            });
        }
    }

    /// The thread's files its checkouts leave as they are on disk until
    /// their content arrives, and why (ADR 0146).
    pub(crate) fn waiting_files(&self, thread: ThreadId) -> Vec<silt_proto::view::WaitingFile> {
        use silt_proto::view::{Waiting, WaitingFile};
        let told = self.fetches.told.lock().expect("never poisoned");
        let mut files = Vec::new();
        let mut paths: Option<HashMap<InodeId, String>> = None;
        for (hash, (family_id, parked)) in &self.fetches.waiting {
            let Some(family) = self.families.get(family_id) else {
                continue;
            };
            let view = family.thread_view(thread);
            for write in parked {
                if self.checkouts.get(&write.checkout).is_none_or(|checkout| checkout.record.thread != thread) {
                    continue;
                }
                let paths =
                    paths.get_or_insert_with(|| view.paths().iter().map(|(path, inode)| (*inode, path.clone())).collect());
                let Some(path) = paths.get(&write.inode) else {
                    continue;
                };
                let text = matches!(view.file(write.inode), Some(FileView::TextBlob(base)) if base == *hash);
                let not_kept = self.store.blobs().not_kept(*hash).filter(|_| told.get(hash).is_none());
                let (why, size, received) = match told.get(hash) {
                    None if let Some(note) = not_kept => {
                        let from = if note.here {
                            self.remote_of(*family_id).map(|remote| remote.config.name.clone())
                        } else {
                            note.from
                        };
                        (Waiting::NotKept { from }, note.size, 0)
                    }
                    None => (Waiting::Asking, None, 0),
                    Some(Err(error)) => (Waiting::Unreachable { error: error.clone() }, None, 0),
                    Some(Ok(state)) => {
                        let why = Waiting::from_state(state);
                        let received = match why {
                            Waiting::Arriving => std::fs::metadata(self.data_dir.join(DOWNLOADS).join(hash.to_string()))
                                .map_or(0, |partial| partial.len()),
                            _ => state.received,
                        };
                        (why, state.size, received)
                    }
                };
                files.push(WaitingFile { path: path.clone(), text, size, received, why });
            }
        }
        // Here, and being written into the checkout.
        let here = |id| self.checkouts.get(&id).is_some_and(|checkout| checkout.record.thread == thread);
        for (path, size, received) in self.writing.progress(here) {
            files.push(WaitingFile { path, text: false, size: Some(size), received, why: Waiting::Arriving });
        }
        silt_proto::view::waiting_listing(files)
    }

    /// Writes the files that waited for blob `hash`, now here, or tries
    /// again later.
    pub(crate) async fn blob_fetched(&mut self, hash: BlobHash, result: Result<Fetch, String>) {
        if let Err(error) = &result {
            warn!(%hash, %error, "could not fetch a file; trying again later");
        }
        if !self.fetches.fetched(hash, &result, Instant::now()) {
            return;
        }
        // A diff says whether a file's content is here.
        self.kept_stats.clear();
        self.fetches.told.lock().expect("never poisoned").remove(&hash);
        let Some((family_id, parked)) = self.fetches.waiting.remove(&hash) else {
            return;
        };
        // Before writing: a write that still waits parks itself again.
        if let Err(error) = self.store.unpark_writes(hash).await {
            warn!(%hash, %error, "could not forget the writes that waited for a file");
        }
        for Parked { checkout: checkout_id, inode, force } in parked {
            let Some(checkout) = self.checkouts.get(&checkout_id) else {
                continue;
            };
            let Some(family) = self.families.get(&family_id) else {
                continue;
            };
            // As the thread has it now, which may have moved on meanwhile.
            let actions = checkout.bridge.reconcile(family, &mut RepoBases::new(&checkout.repo, self.store.blobs()), vec![inode]);
            let written = match self.perform_with(checkout_id, actions, force).await {
                Ok(again) => self.ingest_changed_meanwhile(checkout_id, again).await,
                Err(error) => Err(error),
            };
            if let Err(error) = written {
                warn!(%hash, %error, "could not write a fetched file into its checkout");
            }
        }
    }
}

/// Under the data dir: blobs being downloaded, kept to go on from.
const DOWNLOADS: &str = "downloads";
/// How soon a blob the server lacks yet is asked for again.
const FETCH_RETRY: Duration = Duration::from_secs(2);
/// How soon a blob the server refused or no one kept is asked for again,
/// unless a write names it before then: only a change of the server's
/// limit or a new upload would change the answer.
const WITHHELD_RETRY: Duration = Duration::from_secs(15 * 60);

/// What one try at fetching a blob found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fetch {
    Stored,
    /// Still on its way to the server.
    NotYet,
    /// The server refused it, or no one kept it, so asking again soon
    /// would find the same.
    Withheld,
}

/// Checkout writes waiting for a blob this machine lacks: a large file's
/// content (ADR 0121) or a file's text base (ADR 0146).
#[derive(Debug, Default)]
pub(crate) struct BlobFetches {
    waiting: HashMap<BlobHash, (FamilyId, Vec<Parked>)>,
    fetching: HashSet<BlobHash>,
    next_try: HashMap<BlobHash, Instant>,
    /// What the server last said of each, for the thread to show why its
    /// files wait; written by fetches running off the core.
    told: Told,
}

type Told = std::sync::Arc<Mutex<HashMap<BlobHash, Result<silt_proto::BlobState, String>>>>;

impl BlobFetches {
    /// The blobs a write waits for that are due a try at `now`, and their
    /// families; never one being fetched or `not_kept`.
    fn due(&self, now: Instant, not_kept: impl Fn(BlobHash) -> bool) -> Vec<(BlobHash, FamilyId)> {
        self.waiting
            .iter()
            .filter(|(hash, _)| !self.fetching.contains(*hash))
            .filter(|(hash, _)| !not_kept(**hash))
            .filter(|(hash, _)| self.next_try.get(*hash).is_none_or(|at| *at <= now))
            .map(|(hash, (family, _))| (*hash, *family))
            .collect()
    }

    fn started(&mut self, hash: BlobHash) {
        self.fetching.insert(hash);
    }

    /// Notes a try's outcome and when to try next; `true` when it's here.
    fn fetched(&mut self, hash: BlobHash, result: &Result<Fetch, String>, now: Instant) -> bool {
        self.fetching.remove(&hash);
        let wait = match result {
            Ok(Fetch::Stored) => {
                self.next_try.remove(&hash);
                return true;
            }
            Ok(Fetch::NotYet) => FETCH_RETRY,
            Ok(Fetch::Withheld) => WITHHELD_RETRY,
            Err(_) => DEFERRED_RETRY,
        };
        self.next_try.insert(hash, now + wait);
        false
    }

    /// A write names blob `hash` again: it's asked for at the next chance.
    fn named_again(&mut self, hash: BlobHash) {
        self.next_try.remove(&hash);
    }

    fn tell(&self, hash: BlobHash, said: Result<silt_proto::BlobState, String>) {
        self.told.lock().expect("never poisoned").insert(hash, said);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parked {
    checkout: CheckoutId,
    inode: InodeId,
    force: bool,
}

/// A blob to fetch from `family`'s home server, and where to say what the
/// server said of it.
struct Fetched<'a> {
    family: FamilyId,
    hash: BlobHash,
    told: &'a Told,
}

/// Notes that `family`'s home server has blob `hash`, so eviction may drop
/// it (ADR 0155). Not noted, it's only kept longer.
pub(crate) async fn acknowledge(store: &Store, family: FamilyId, hash: BlobHash) {
    if let Err(error) = store.blobs().acknowledge(family, vec![hash]).await {
        warn!(%hash, %error, "could not note that the server has a file");
    }
}

/// Streams blob `hash` from the server into the store, going on from what
/// an earlier try left.
async fn fetch_blob(
    remote: &Remote,
    store: &Store,
    downloads: &std::path::Path,
    Fetched { family, hash, told }: Fetched<'_>,
) -> Result<Fetch, RemoteError> {
    if store.blobs().contains(hash) {
        return Ok(Fetch::Stored);
    }
    let state = remote.blob_state(hash).await?;
    note_if_not_kept(store, hash, &state);
    let (stored, withheld) = (state.stored, state.refused.is_some() || state.not_kept);
    told.lock().expect("never poisoned").insert(hash, Ok(state));
    if !stored {
        return Ok(if withheld { Fetch::Withheld } else { Fetch::NotYet });
    }
    tokio::fs::create_dir_all(downloads).await?;
    let partial = downloads.join(hash.to_string());
    remote.download_blob(hash, &partial).await?;
    let (stored, _) = store.blobs().put_file(&partial, true).await?;
    let _ = tokio::fs::remove_file(&partial).await;
    if stored != hash {
        store.blobs().remove(stored).await?;
        return Err(RemoteError::Io(std::io::Error::other(format!("the server's copy of {hash} doesn't match its hash"))));
    }
    acknowledge(store, family, hash).await;
    Ok(Fetch::Stored)
}

/// Notes blob `hash` as not kept when its server says so, so this machine
/// stops asking for it and says why (ADR 0146).
pub(crate) fn note_if_not_kept(store: &Store, hash: BlobHash, state: &silt_proto::BlobState) {
    let blobs = store.blobs();
    if !state.not_kept || state.stored || blobs.not_kept(hash).is_some() {
        return;
    }
    let note = silt_store::NotKeptNote { size: state.size, from: state.from.clone(), sent: true, ..Default::default() };
    if let Err(error) = blobs.note_not_kept(hash, &note) {
        warn!(%hash, %error, "could not note a file as not kept");
    }
}

pub(crate) fn thread_info(thread: &ThreadRecord) -> ThreadInfo {
    ThreadInfo {
        id: thread.id,
        family: thread.family,
        repo: thread.repo.clone(),
        created_ms: thread.created_ms,
        lease: None,
        owner: String::new(),
        collaborators: Vec::new(),
    }
}

/// Where the thread's clone fetches from, without credentials (ADR 0023).
pub(crate) fn origin_url(thread: &ThreadRecord) -> Option<String> {
    if thread.repo_root.as_os_str().is_empty() {
        return None;
    }
    let url = silt_git::Repo::discover(&thread.repo_root).ok()?.remote_url("origin").ok()??;
    Some(silt_proto::shareable_url(&url))
}

/// While this file is in the data dir, large files wait to upload: for
/// tests that show the deltas don't wait for them.
const HOLD_UPLOADS: &str = "hold-uploads";

/// How long after a try at the large files waiting to upload the next starts.
const DEFERRED_RETRY: Duration = Duration::from_secs(60);

/// The large files uploaded after their deltas (ADR 0121).
#[derive(Debug, Default)]
pub(crate) struct DeferredUploads {
    running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// When the last try failed, to wait a while before the next.
    failed: std::sync::Arc<Mutex<Option<Instant>>>,
    /// The large files of each family's push in flight, sent only once the
    /// server has answered it, so they never go before their deltas.
    awaiting_push: HashMap<FamilyId, (u64, Vec<BlobHash>)>,
}

pub(crate) struct PushBatch {
    family: FamilyId,
    epoch: u64,
    deltas: Vec<Delta>,
    /// Uploaded before the deltas.
    blobs: Vec<BlobHash>,
    /// Large attachments, uploaded after them (ADR 0121).
    deferred: Vec<BlobHash>,
    /// Large files of the tree, held back until Hand off (ADR 0146).
    held: Vec<BlobHash>,
}

impl PushBatch {
    pub(crate) fn len(&self) -> usize {
        self.deltas.len()
    }
}

/// How the server answered a push, for `Core::pushed`.
pub(crate) struct PushAnswer {
    pub(crate) family: FamilyId,
    pub(crate) epoch: u64,
    pub(crate) generation: Option<u64>,
    pub(crate) outcome: Outcome,
    pub(crate) error: Option<String>,
}

impl From<PushAnswer> for Event {
    fn from(answer: PushAnswer) -> Self {
        let PushAnswer { family, epoch, generation, outcome, error } = answer;
        Event::Pushed { family, epoch, generation, outcome, error }
    }
}

pub(crate) async fn send_push(
    remote: &Remote,
    store: &Store,
    uploaded: &Mutex<HashSet<BlobHash>>,
    batch: PushBatch,
) -> PushAnswer {
    let PushBatch { family, epoch, deltas, blobs, deferred, held } = batch;
    // Lost before this push named it: now it's known for which family.
    for hash in blobs.iter().chain(&held) {
        if let Some(note) = store.blobs().not_kept(*hash).filter(|note| note.here && note.family.is_none()) {
            let note = silt_store::NotKeptNote { family: Some(family.to_string()), ..note };
            if let Err(error) = store.blobs().note_not_kept(*hash, &note) {
                warn!(%hash, %error, "could not note a file as not kept");
            }
        }
    }
    // Small blobs go before their deltas, so others can fetch what the
    // deltas name; large attachments after, noted first so a restart still
    // sends them; large files of the tree wait for Hand off. A checkout
    // lacking one leaves its file be until it arrives.
    for hash in deferred {
        if let Err(error) = store.blobs().defer_upload(hash, &family.to_string()).await {
            tracing::warn!(%hash, %error, "could not note a file to upload");
        }
    }
    let held: Vec<silt_proto::HeldBlob> = held
        .into_iter()
        .filter(|hash| !uploaded.lock().expect("lock").contains(hash))
        .filter_map(|hash| Some(silt_proto::HeldBlob { hash, size: store.blobs().size(hash)? }))
        .collect();
    for blob in &held {
        if let Err(error) = store.blobs().hold_upload(blob.hash, &family.to_string()).await {
            tracing::warn!(hash = %blob.hash, %error, "could not note a file held back");
        }
    }
    let on_server = match upload_blobs(remote, store, uploaded, blobs).await {
        Ok(on_server) => on_server,
        Err(error) => {
            return PushAnswer {
                family,
                epoch,
                generation: None,
                outcome: Outcome::Failed,
                error: Some(format!("could not upload a file to the server: {error}")),
            };
        }
    };
    let (generation, outcome, error) = remote.push(family, deltas).await;
    // Only once the deltas naming them are there too, so the server keeps
    // them rather than collect them as named by nothing.
    if error.is_none()
        && let Err(error) = store.blobs().acknowledge(family, on_server).await
    {
        tracing::warn!(%error, "could not note which files the server has");
    }
    if error.is_none() {
        send_not_kept(remote, store, family).await;
    }
    // Others can then say how large what they wait for is, and a server
    // that won't keep one says so now rather than at Hand off.
    if error.is_none()
        && !held.is_empty()
        && let Err(error) = remote.note_held(&held).await
    {
        tracing::warn!(%error, "could not tell the server the sizes of the files held back");
    }
    PushAnswer { family, epoch, generation, outcome, error: error.map(|error| error.to_string()) }
}

/// Tells the family's server, once each, of the blobs this machine held back
/// for it and lost before uploading them (ADR 0146). Those still held back
/// are looked at first, by their stat, which notes any changed since.
pub(crate) async fn send_not_kept(remote: &Remote, store: &Store, family: FamilyId) {
    let (family, blobs) = (family.to_string(), store.blobs());
    for (hash, held_for) in blobs.held_uploads().unwrap_or_default() {
        if held_for == family || held_for.is_empty() {
            blobs.contains(hash);
        }
    }
    let unsent: Vec<silt_proto::NotKeptBlob> = blobs
        .not_kept_blobs()
        .into_iter()
        .filter(|(_, note)| note.here && !note.sent && note.family.as_deref() == Some(family.as_str()))
        .map(|(hash, note)| silt_proto::NotKeptBlob { hash, size: note.size })
        .collect();
    if unsent.is_empty() {
        return;
    }
    match remote.note_not_kept(unsent.clone()).await {
        Ok(()) => {
            for silt_proto::NotKeptBlob { hash, .. } in unsent {
                if let Err(error) = blobs.sent_not_kept(hash) {
                    warn!(%hash, %error, "could not note that the server heard a file wasn't kept");
                }
            }
        }
        Err(error) => warn!(%error, "could not tell the server which files weren't kept; trying again at the next push"),
    }
}

/// The blobs a push's deltas name, by when each uploads.
struct Referenced {
    before: Vec<BlobHash>,
    after: Vec<BlobHash>,
    held: Vec<BlobHash>,
}

/// The blobs the deltas name, by [`silt_proto::upload_when`]: those to
/// upload before them; large attachments, after, so a large file never
/// holds back the conversation (ADR 0121); and large files of the tree,
/// held back until Hand off (ADR 0146). A blob named both ways goes the
/// soonest way.
fn referenced_blobs(deltas: &[Delta], blobs: &silt_store::BlobStore) -> Referenced {
    use silt_proto::UploadWhen;
    let (mut before, mut after, mut held) = (Vec::new(), Vec::new(), Vec::new());
    for delta in deltas {
        let Some(hash) = delta.blob() else {
            continue;
        };
        match silt_proto::upload_when(&delta.op, blobs.size(hash)) {
            UploadWhen::BeforeDeltas => before.push(hash),
            UploadWhen::AfterDeltas => after.push(hash),
            UploadWhen::OnHandoff => held.push(hash),
        }
    }
    let mut seen = HashSet::new();
    after.retain(|hash| !before.contains(hash) && seen.insert(*hash));
    held.retain(|hash| !before.contains(hash) && !after.contains(hash) && seen.insert(*hash));
    Referenced { before, after, held }
}

/// Sends the large files waiting since their deltas went, one at a time,
/// each going on from what the server has (ADR 0121). One that fails stays
/// noted for the next try.
pub(crate) async fn upload_deferred(store: &Store, waiting: Vec<(BlobHash, FamilyId, Remote)>) -> Result<(), String> {
    for (hash, family, remote) in waiting {
        let Ok(blob) = store.blobs().open(hash) else {
            // Erased since: nothing to send.
            let _ = store.blobs().uploaded(hash).await;
            continue;
        };
        match remote.upload_blob(hash, blob).await {
            Ok(()) => {
                let _ = store.blobs().uploaded(hash).await;
                acknowledge(store, family, hash).await;
            }
            // Too large for this server: it stays on this machine, and isn't
            // tried again until the daemon starts again.
            Err(RemoteError::TooLarge(message)) => {
                tracing::warn!(%hash, %message, "the server won't keep this file");
                let _ = store.blobs().note_refused(hash, &message).await;
                let _ = store.blobs().uploaded(hash).await;
            }
            Err(error) => return Err(format!("could not upload file {hash}: {error}")),
        }
    }
    Ok(())
}

/// Sends the server the blobs it hasn't had from here yet, and says which
/// of those here it has. A blob missing here came from elsewhere, so the
/// server has it already.
async fn upload_blobs(
    remote: &Remote,
    store: &Store,
    uploaded: &Mutex<HashSet<BlobHash>>,
    blobs: Vec<BlobHash>,
) -> Result<Vec<BlobHash>, RemoteError> {
    let mut on_server = Vec::new();
    for hash in blobs {
        if uploaded.lock().expect("lock").contains(&hash) {
            if store.blobs().refused(hash).is_none() {
                on_server.push(hash);
            }
            continue;
        }
        let Ok(blob) = store.blobs().open(hash) else {
            continue;
        };
        match remote.upload_blob(hash, blob).await {
            // Over the server's cap: it stays here, and the deltas go, rather
            // than hold up everything after them (ADR 0121).
            Err(RemoteError::TooLarge(message)) => {
                warn!(%hash, %message, "the server won't keep this file");
                let _ = store.blobs().note_refused(hash, &message).await;
            }
            outcome => {
                outcome?;
                on_server.push(hash);
            }
        }
        uploaded.lock().expect("lock").insert(hash);
    }
    Ok(on_server)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many times a write waiting for `hash` asks the server over
    /// `span`, the server answering `answer` each time.
    fn asks(fetches: &mut BlobFetches, hash: BlobHash, answer: Fetch, start: Instant, span: Duration) -> usize {
        let mut asked = 0;
        let mut now = start;
        while now < start + span {
            for (due, _) in fetches.due(now, |_| false) {
                assert_eq!(due, hash);
                asked += 1;
                fetches.started(due);
                assert!(!fetches.fetched(due, &Ok(answer), now));
            }
            now += Duration::from_millis(100);
        }
        asked
    }

    fn waiting_for(hash: BlobHash) -> BlobFetches {
        let mut fetches = BlobFetches::default();
        let write = Parked {
            checkout: CheckoutId(1),
            inode: InodeId(DeltaId::new(silt_types::ActorId(1), silt_types::Lamport(7))),
            force: false,
        };
        fetches.waiting.insert(hash, (FamilyId(1), vec![write]));
        fetches
    }

    #[test]
    fn a_refused_blob_is_asked_for_once_until_a_write_names_it_again() {
        let hash = BlobHash([9; 32]);
        let start = Instant::now();

        // One still uploading is asked for every couple of seconds.
        let uploading = asks(&mut waiting_for(hash), hash, Fetch::NotYet, start, Duration::from_secs(60));
        assert!(uploading >= 20, "asked {uploading} times");

        // A refused one once, and its write still waits.
        let mut fetches = waiting_for(hash);
        assert_eq!(asks(&mut fetches, hash, Fetch::Withheld, start, Duration::from_secs(60)), 1);
        assert!(fetches.waiting.contains_key(&hash), "still listed as waiting");

        // Named again by a write, it's asked for once more.
        let later = start + Duration::from_secs(60);
        fetches.named_again(hash);
        assert_eq!(asks(&mut fetches, hash, Fetch::Withheld, later, Duration::from_secs(60)), 1);

        // And after the long wait, again.
        let much_later = later + WITHHELD_RETRY;
        assert_eq!(asks(&mut fetches, hash, Fetch::Withheld, much_later, Duration::from_secs(60)), 1);
    }

    #[test]
    fn a_blob_no_one_kept_is_never_asked_for() {
        let hash = BlobHash([4; 32]);
        let fetches = waiting_for(hash);
        assert!(fetches.due(Instant::now(), |_| true).is_empty());
    }
}
