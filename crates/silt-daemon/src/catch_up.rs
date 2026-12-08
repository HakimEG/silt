//! Taking in what other writers stored (ADR 0018). A hook that captured
//! without the daemon wrote deltas, disk state and transcript offsets that
//! the daemon holds older copies of. Writers take turns through the capture
//! lock, so the daemon only has to look at the start of each turn, and only
//! when the store changed since the end of its last one.

use std::collections::{BTreeMap, HashMap, HashSet};

use silt_checkout::Bridge;
use silt_log::{Applied, Delta, Family};
use silt_store::CheckoutId;
use silt_sync::ClientSync;
use silt_types::{DeltaId, FamilyId, ThreadId};
use tracing::warn;

use crate::core::{Core, CoreError, RepoBases, stored_entries};
use crate::homes::Home;
use crate::load;
use crate::log_hub::Side;
use crate::sessions::read_recorded;

impl Core {
    /// Takes in what others stored since this core's last turn: the other
    /// side of its daemon, and other processes.
    pub(crate) async fn catch_up_with_store(&mut self) -> Result<(), CoreError> {
        let taken = self.log.take(self.side, |family| self.follows(family)).await?;
        if self.side.is_some() {
            self.reread_records().await?;
        }
        for family in taken.replaced {
            if let Err(error) = self.read_again(family).await {
                warn!(%error, %family, "could not read again a family whose log was replaced; it's let go of");
                self.let_go(family);
            }
        }
        // A daemon's other side writes to the store all the time, so with
        // two only what another process's deltas show counts as its writing.
        let elsewhere = match self.side {
            None => taken.changed,
            Some(_) => taken.grown.iter().any(|grown| grown.elsewhere),
        };
        if elsewhere {
            for record in self.store.threads().await? {
                self.threads.entry(record.id).or_insert(record);
            }
        }
        let mut grown = Vec::new();
        for mut taken in taken.grown {
            let (family, deltas) = (taken.family, std::mem::take(&mut taken.deltas));
            if !taken.elsewhere {
                // The rest was handed out too, and is taken in whatever
                // becomes of this.
                if let Err(error) = self.take_in_other_sides(family, taken.first && taken.projected, deltas).await {
                    warn!(%error, %family, "could not take in what the daemon's other side stored");
                }
                continue;
            }
            let fresh = match self.take_in(family, taken.first, deltas).await {
                Ok(fresh) => fresh,
                Err(error) => {
                    self.log.put_back(&taken).await;
                    return Err(error);
                }
            };
            if self.is_agents() {
                self.announce_family(family, &fresh);
            }
            grown.push((family, fresh));
        }
        if !elsewhere {
            return Ok(());
        }
        // A checkout held already may have been given to another thread.
        for record in self.store.checkouts().await? {
            let held = self.checkouts.get(&record.id).map(|checkout| &checkout.record);
            if held != Some(&record) && record.path.exists() && self.follows_thread(record.thread) {
                let entries = if self.is_files() { stored_entries(&self.store, record.id).await? } else { BTreeMap::new() };
                self.start_checkout(record, entries)?;
            }
        }
        if self.is_files() {
            self.take_parked_writes().await?;
        }
        let taken = self.sessions.len();
        if self.is_agents() {
            let known: HashSet<(String, String)> =
                self.sessions.iter().map(|session| (session.record.agent.clone(), session.record.session_id.clone())).collect();
            let new: Vec<_> = self
                .store
                .sessions()
                .await?
                .into_iter()
                .filter(|record| {
                    !known.contains(&(record.agent.clone(), record.session_id.clone())) && self.follows_thread(record.thread)
                })
                .collect();
            self.take_sessions(new).await?;
        }
        for (family_id, deltas) in grown {
            self.refresh(family_id, &deltas, taken).await?;
        }
        let stored = self.store.secrets().await?;
        let learned: Vec<String> = stored.into_iter().filter(|secret| self.known_secrets.insert(secret.clone())).collect();
        if !learned.is_empty() {
            self.redactor = self.redactor.clone().with(learned);
        }
        Ok(())
    }

    /// Reads again a family whose log the daemon's other side replaced, as
    /// when it purges a thread: the copy here holds what's gone. One with
    /// no thread left is forgotten.
    async fn read_again(&mut self, family: FamilyId) -> Result<(), CoreError> {
        if !self.threads.values().any(|record| record.family == family) {
            self.families.remove(&family);
            return Ok(());
        }
        if self.families.is_loaded(&family) { self.reload_family(family).await } else { Ok(()) }
    }

    /// Reads thread and checkout records again when the daemon's other side
    /// wrote any since this one last looked: it keeps them in memory too.
    async fn reread_records(&mut self) -> Result<(), CoreError> {
        let written = self.store.records_written();
        if self.records_seen == written {
            return Ok(());
        }
        self.kept_stats.clear();
        self.clones = self
            .store
            .clones()
            .await?
            .into_iter()
            .filter(|(_, path)| path.join(".git").exists() || silt_git::is_recorded_folder(path))
            .collect();
        self.homes =
            self.store.family_homes().await?.into_iter().map(|(family, home)| (family, Home::from_stored(home))).collect();
        self.project_homes =
            self.store.project_homes().await?.into_iter().map(|(repo, home)| (repo, Home::from_stored(home))).collect();
        self.load_workspaces().await?;
        self.deleted = self.store.deleted_threads().await?.into_iter().collect();
        if self.side == Some(Side::Files) {
            self.remotes = crate::remote::load_sign_ins(&self.data_dir).into_iter().map(crate::remote::Remote::new).collect();
        }
        let stored: HashMap<ThreadId, silt_store::ThreadRecord> =
            self.store.threads().await?.into_iter().map(|record| (record.id, record)).collect();
        self.threads.retain(|thread, _| stored.contains_key(thread));
        for (thread, record) in stored {
            if !self.families.knows(&record.family) {
                let root = (!record.repo_root.as_os_str().is_empty())
                    .then(|| silt_git::Repo::discover(&record.repo_root).ok().map(|repo| repo.root().to_owned()))
                    .flatten();
                self.families.know(record.family, root);
                if self.is_agents() && !self.syncs.contains_key(&record.family) {
                    let state = self.store.sync_state(record.family).await?;
                    let sync = ClientSync::new(state.generation, state.pushed, state.pulled, state.last_pulled, state.view);
                    self.syncs.insert(record.family, sync);
                }
            }
            self.threads.insert(thread, record);
        }
        // A thread purged on the agent's side takes its checkouts with it.
        if self.side == Some(Side::Files) {
            let threads = &self.threads;
            self.checkouts.retain(|_, checkout| threads.contains_key(&checkout.record.thread));
        }
        // The files' side holds each checkout as it makes or moves it; the
        // agent's side only keeps where they are.
        if self.side == Some(Side::Agent) {
            let stored: HashMap<CheckoutId, silt_store::CheckoutRecord> =
                self.store.checkouts().await?.into_iter().map(|record| (record.id, record)).collect();
            self.checkouts.retain(|id, _| stored.contains_key(id));
            for (id, record) in stored {
                let held = self.checkouts.get(&id).map(|checkout| &checkout.record);
                if held != Some(&record) && record.path.exists() && self.threads.contains_key(&record.thread) {
                    // One row that can't be held, as when its clone is
                    // gone, doesn't keep the rest from being read.
                    if let Err(error) = self.start_checkout(record, BTreeMap::new()) {
                        warn!(%error, checkout = %id, "could not take on a checkout the files' side holds");
                    }
                }
            }
        }
        // Once read: a failure above has them read again at the next turn.
        self.records_seen = written;
        Ok(())
    }

    /// Adds what the daemon's other side committed to the family here. One
    /// that isn't held is read from the store, with these, when it's next
    /// used. The files' side then writes into its checkouts what the agent's
    /// took in from elsewhere, as pulling it did when there was one side.
    async fn take_in_other_sides(&mut self, family_id: FamilyId, made: bool, deltas: Vec<Delta>) -> Result<(), CoreError> {
        // A family the other side just made, and holds projected, is held
        // the same here: these are all of it, and a family with no clone
        // can't be read back projected from the store.
        if made && !self.families.is_loaded(&family_id) {
            let repo = self.family_repo(family_id).ok();
            let mut family = Family::new();
            let mut bases = RepoBases::maybe(repo.as_ref(), self.store.blobs());
            if deltas.iter().all(|delta| family.apply(delta.clone(), &mut bases).is_ok()) {
                let root = repo.map(|repo| repo.root().to_owned());
                let loaded = load::Loaded::Projected { family: Box::new(family), covered: 0, outdated: false };
                self.families.hold(family_id, loaded, root);
                if self.side == Some(Side::Agent) {
                    self.announce_family(family_id, &deltas);
                }
                return Ok(());
            }
        }
        if !self.families.is_loaded(&family_id) {
            // A load on its way may have read the store before these.
            if self.waiting.loads(&family_id) {
                self.unapplied.entry(family_id).or_default().extend(deltas);
            }
            return Ok(());
        }
        if let Some(raw) = self.families.raw_mut(&family_id) {
            let held: HashSet<DeltaId> = raw.iter().map(|delta| delta.span.first()).collect();
            raw.extend(deltas.into_iter().filter(|delta| !held.contains(&delta.span.first())));
            return Ok(());
        }
        // A family made with no clone, as an imported session's, has none
        // to read git's texts from, and none it needs them for.
        let repo = self.family_repo(family_id).ok();
        let mut heads_before = HashMap::new();
        for checkout in self.checkouts.values().filter(|checkout| checkout.family == family_id) {
            heads_before.insert(checkout.record.thread, self.families[&family_id].thread_head(checkout.record.thread));
        }
        let family = self.families.get_mut(&family_id).expect("checked above");
        let mut fresh = Vec::new();
        for delta in deltas {
            match family.apply(delta.clone(), &mut RepoBases::maybe(repo.as_ref(), self.store.blobs())) {
                Ok(Applied::New) => fresh.push(delta),
                Ok(Applied::AlreadyKnown) => {}
                Err(error) => {
                    warn!(%error, id = %delta.span.first(), "skipping a delta the daemon's other side stored that doesn't apply here")
                }
            }
        }
        if fresh.is_empty() {
            return Ok(());
        }
        if self.side == Some(Side::Files) {
            self.lease_changes(&fresh, &heads_before).await?;
            self.update_checkouts(family_id, &fresh).await?;
        } else {
            self.announce_family(family_id, &fresh);
        }
        Ok(())
    }

    /// What the other side committed while a family loaded is added to it
    /// once it's held.
    pub(crate) async fn take_in_unapplied(&mut self, family_id: FamilyId) {
        if let Some(deltas) = self.unapplied.remove(&family_id)
            && let Err(error) = Box::pin(self.take_in_other_sides(family_id, false, deltas)).await
        {
            warn!(%error, family = %family_id, "could not take in what the other side stored while the family loaded");
        }
    }

    /// Whether this core takes in what others store of the family: the
    /// daemon all of it, any other process only the families it holds.
    fn follows(&self, family: FamilyId) -> bool {
        self.resident || self.families.knows(&family)
    }

    fn follows_thread(&self, thread: ThreadId) -> bool {
        self.threads.get(&thread).is_some_and(|record| self.follows(record.family))
    }

    /// Remembers what the store holds at the end of this daemon's turn, so
    /// what it wrote itself isn't taken in again.
    pub(crate) async fn end_turn(&mut self) -> Result<(), CoreError> {
        // With two sides the store changes all the time; each is handed
        // what the other committed instead.
        if self.side.is_none() {
            self.log.settle().await?;
        }
        Ok(())
    }

    /// Adds `deltas`, stored by another writer, to the family here, or loads
    /// a family `new` to this daemon. Returns those it didn't hold yet: a
    /// daemon loading without its turn may have read some already.
    async fn take_in(&mut self, family_id: FamilyId, new: bool, deltas: Vec<Delta>) -> Result<Vec<Delta>, CoreError> {
        // A family not held is loaded whole, what was just stored with it.
        if new || !self.families.is_loaded(&family_id) {
            let repo = self.family_repo(family_id).ok();
            let loaded = load::family(&self.store, family_id, repo.as_ref()).await?;
            self.take_loaded(family_id, loaded, repo.as_ref());
            let state = self.store.sync_state(family_id).await?;
            self.syncs
                .entry(family_id)
                .or_insert_with(|| ClientSync::new(state.generation, state.pushed, state.pulled, state.last_pulled, state.view));
            return Ok(Vec::new());
        }
        if let Some(raw) = self.families.raw_mut(&family_id) {
            let held: HashSet<DeltaId> = raw.iter().map(|delta| delta.span.first()).collect();
            let fresh: Vec<Delta> = deltas.into_iter().filter(|delta| !held.contains(&delta.span.first())).collect();
            raw.extend_from_slice(&fresh);
            return Ok(fresh);
        }
        let repo = self.family_repo(family_id)?;
        let family = self.families.get_mut(&family_id).expect("checked above");
        let mut fresh = Vec::new();
        for delta in deltas {
            match family.apply(delta.clone(), &mut RepoBases::new(&repo, self.store.blobs())) {
                Ok(Applied::New) => fresh.push(delta),
                Ok(Applied::AlreadyKnown) => {}
                Err(error) => warn!(%error, "skipping a delta another writer stored that doesn't apply here"),
            }
        }
        Ok(fresh)
    }

    /// Brings what this daemon keeps beside a family in line with the store
    /// after others wrote `deltas` to it: its checkouts' records of the
    /// disk, its sessions' read positions and readers, its sync progress.
    /// Sessions from `taken` on were just loaded with all of it.
    async fn refresh(&mut self, family_id: FamilyId, deltas: &[Delta], taken: usize) -> Result<(), CoreError> {
        let checkouts: Vec<_> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.family == family_id).map(|(id, _)| *id).collect();
        for id in checkouts {
            let entries = stored_entries(&self.store, id).await?;
            let checkout = self.checkouts.get_mut(&id).expect("listed above");
            checkout.bridge = Bridge::new(checkout.record.actor, checkout.record.thread, entries);
        }
        let sessions: Vec<usize> = (0..taken).filter(|index| self.sessions[*index].family == family_id).collect();
        for index in sessions {
            let offsets = self.stored_offsets(&self.sessions[index].record).await?;
            let session = &mut self.sessions[index];
            session.transcript = offsets.get("main").map(|offset| offset.path.clone()).or(session.transcript.take());
            session.offsets = offsets;
        }
        read_recorded(&mut self.sessions[..taken], deltas);
        let state = self.store.sync_state(family_id).await?;
        if let Some(sync) = self.syncs.get_mut(&family_id) {
            sync.caught_up(&ClientSync::new(state.generation, state.pushed, state.pulled, state.last_pulled, state.view));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use silt_log::{Author, ConvOp, Family, Op};
    use silt_store::{Store, ThreadRecord};
    use silt_types::{ActorId, ThreadId};
    use tokio::sync::mpsc;

    use super::*;

    const THREAD: ThreadId = ThreadId(7);
    const FAMILY: FamilyId = FamilyId(9);

    /// What a hook writing as actor 2 would record next, having read `log`.
    fn titled(log: &[Delta], title: &str) -> Delta {
        let mut family = Family::new();
        for delta in log {
            family.apply(delta.clone(), &mut std::collections::HashMap::new()).expect("applies");
        }
        let head = family.thread_head(THREAD);
        family.delta(ActorId(2), THREAD, Author::User, 0, head, Op::Conv(ConvOp::Title(title.into())))
    }

    /// A store with one thread in a clone; the directories go with it.
    async fn store_with_thread() -> (tempfile::TempDir, tempfile::TempDir, Store) {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        assert!(Command::new("git").args(["init", "-q"]).current_dir(repo.path()).status().expect("git").success());
        let store = Store::open(data.path()).await.expect("opens");
        let thread = ThreadRecord {
            id: THREAD,
            family: FAMILY,
            repo_root: repo.path().to_owned(),
            repo: "example.com/repo".into(),
            created_ms: 1,
            owner: String::new(),
        };
        store.create_thread(&thread).await.expect("thread");
        (data, repo, store)
    }

    #[tokio::test]
    async fn what_a_load_read_already_is_not_taken_in_again() {
        let (data, _repo, store) = store_with_thread().await;
        let early = titled(&[], "stored while the daemon loaded");
        store.append_deltas(FAMILY, std::slice::from_ref(&early)).await.expect("appends");
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        // As if the load noted the store's positions before that was stored.
        core.log.unsee(FAMILY).await;
        core.catch_up_with_store().await.expect("takes in");
        assert_eq!(core.families[&FAMILY].log(), [early]);
    }

    #[tokio::test]
    async fn what_another_writer_stored_is_taken_in_once() {
        let (data, _repo, store) = store_with_thread().await;
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        core.catch_up_with_store().await.expect("nothing to take in");

        let hook = Store::open(data.path()).await.expect("another process opens it");
        let stored = titled(&[], "from the hook");
        hook.append_deltas(FAMILY, std::slice::from_ref(&stored)).await.expect("appends");
        core.catch_up_with_store().await.expect("takes in");
        assert_eq!(core.families[&FAMILY].log(), [stored]);
        assert_eq!(core.families[&FAMILY].thread(THREAD).and_then(|state| state.title()), Some("from the hook"));

        core.append_conv(FAMILY, THREAD, Author::User, ConvOp::Title("from the daemon".into())).await.expect("appends");
        core.end_turn().await.expect("notes");
        core.catch_up_with_store().await.expect("nothing new");
        assert_eq!(core.families[&FAMILY].log().len(), 2, "its own write isn't taken in again");
        let later = titled(core.families[&FAMILY].log(), "later");
        hook.append_deltas(FAMILY, std::slice::from_ref(&later)).await.expect("appends");
        core.catch_up_with_store().await.expect("takes in");
        assert_eq!(core.families[&FAMILY].log().len(), 3);
    }
}
