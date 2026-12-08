//! The one place deltas are appended to the store, and where what others
//! appended is noticed (ADR 0169). Each side of the daemon writes through
//! it, one transaction at a time, and is handed at the start of each of its
//! turns what was committed since by the other side or by another process,
//! in the order the store took it. A delta therefore reaches the other side
//! only once it's stored, with everything it builds on stored before it.
//!
//! **The agent's side's copy of a log is in the store's order.** A log's
//! positions name its deltas: a snapshot covers the first so many, and a
//! push sends from one position to another. So the agent's side, which
//! takes the snapshots and pushes, holds the log's order for each of its
//! turns ([`LogHub::order`]): it takes in what was committed before, and
//! nothing else is committed until its turn ends. The files' side commits
//! between those turns, and waits for one to end if it must, as it may.
//! Its own copy is then in another order wherever the two wrote at once,
//! which is why it keeps nothing that counts positions.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use silt_log::Delta;
use silt_store::{Store, StoreError};
use silt_types::FamilyId;
use tokio::sync::{Mutex, mpsc};

use crate::core::Event;

/// The daemon's two sides (ADR 0169), each with its own copy of a family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Side {
    /// The conversation: threads, sessions and agents.
    Agent,
    /// Checkouts and what's recorded of them.
    Files,
}

/// Who commits: a side of a daemon or a process with one, and whether it
/// holds the family projected.
#[derive(Debug, Clone, Copy)]
pub(crate) struct By {
    pub(crate) side: Option<Side>,
    pub(crate) projected: bool,
}

/// What one commit added to a family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grown {
    pub(crate) family: FamilyId,
    pub(crate) deltas: Vec<Delta>,
    /// The first this process hears of the family, and whether who
    /// committed it holds the family projected, not as its deltas alone.
    pub(crate) first: bool,
    pub(crate) projected: bool,
    /// Where the family ended before these, for what another process stored.
    after: Option<i64>,
    /// Stored by another process, which wrote more than deltas: what this
    /// process keeps beside the family is read again.
    pub(crate) elsewhere: bool,
}

/// What a turn starts from.
#[derive(Debug, Default)]
pub(crate) struct Taken {
    /// Whether anyone committed anything to the store since the last look.
    pub(crate) changed: bool,
    pub(crate) grown: Vec<Grown>,
    /// The families whose logs another side replaced in the store: this
    /// side's copies of them are read again.
    pub(crate) replaced: Vec<FamilyId>,
}

#[derive(Clone)]
pub(crate) struct LogHub(Arc<Hub>);

struct Hub {
    store: Store,
    state: Mutex<State>,
    /// Held by whoever may commit now.
    order: Arc<Mutex<()>>,
}

/// The log's order, held: nothing else is committed until it's dropped.
pub(crate) struct Order(#[expect(dead_code, reason = "held for what dropping it lets go of")] tokio::sync::OwnedMutexGuard<()>);

#[derive(Default)]
struct State {
    /// The position of each family's last stored delta this process wrote
    /// or took in.
    positions: HashMap<FamilyId, i64>,
    /// What each side has yet to take in, in the order it was committed;
    /// `None` is a process with one side, a hook's or a test's.
    waiting: HashMap<Option<Side>, Vec<Grown>>,
    /// The families each side holds a copy of from before their logs were
    /// replaced: it appends nothing to them until it has read them again.
    replaced: HashMap<Option<Side>, HashSet<FamilyId>>,
    /// How each side of a daemon is given a turn, and whether it was asked
    /// to take one since its last.
    wakes: HashMap<Side, (mpsc::UnboundedSender<Event>, bool)>,
}

impl State {
    /// Gives every side but `by` a turn, unless one is already on its way:
    /// what `by` just did reaches them at the start of it. A side with
    /// nothing else to do would otherwise hear of it at its next tick.
    fn wake_others(&mut self, by: Option<Side>) {
        for (side, (events, asked)) in &mut self.wakes {
            if Some(*side) != by && !std::mem::replace(asked, true) {
                let _ = events.send(Event::Job(Box::new(|_| Box::pin(async {}))));
            }
        }
    }
}

impl LogHub {
    pub(crate) fn new(store: Store) -> Self {
        Self(Arc::new(Hub { store, state: Mutex::default(), order: Arc::default() }))
    }

    /// Starts from what the store holds now: whoever loads a family after
    /// this reads at least that much of it.
    pub(crate) async fn start(&self) -> Result<(), StoreError> {
        let mut state = self.0.state.lock().await;
        state.positions = self.0.store.positions().await?;
        Ok(())
    }

    /// Holds the log's order for a turn of the agent's side: what the
    /// files' side commits meanwhile waits for it to be dropped.
    pub(crate) async fn order(&self) -> Order {
        Order(Arc::clone(&self.0.order).lock_owned().await)
    }

    /// `side` takes turns here from now on: what any other side commits
    /// waits for it.
    pub(crate) async fn join(&self, side: Side) {
        self.0.state.lock().await.waiting.entry(Some(side)).or_default();
    }

    /// `side`'s loop reads `events`: it's given a turn when another side
    /// commits.
    pub(crate) async fn wakes(&self, side: Side, events: mpsc::UnboundedSender<Event>) {
        self.0.state.lock().await.wakes.insert(side, (events, false));
    }

    /// The position of the family's last stored delta taken in here.
    pub(crate) async fn position(&self, family: FamilyId) -> Option<i64> {
        self.0.state.lock().await.positions.get(&family).copied()
    }

    /// Runs `write`, a transaction that appends `deltas` to `family`, with
    /// no other commit between it and noting where the family then ends,
    /// and leaves the deltas for every other side. The agent's side holds
    /// the log's order for its turn already; anyone else waits for it.
    pub(crate) async fn commit<W>(&self, by: By, family: FamilyId, deltas: &[Delta], write: W) -> Result<(), StoreError>
    where
        W: Future<Output = Result<(), StoreError>>,
    {
        let By { side: by, projected } = by;
        let _order = match by {
            Some(Side::Agent) => None,
            _ => Some(self.0.order.lock().await),
        };
        let mut state = self.0.state.lock().await;
        // What it would append descends from deltas that may be gone.
        if state.replaced.get(&by).is_some_and(|replaced| replaced.contains(&family)) {
            return Err(StoreError::Replaced);
        }
        write.await?;
        let first = !state.positions.contains_key(&family);
        if let Some(position) = self.0.store.position(family).await? {
            state.positions.insert(family, position);
        }
        if deltas.is_empty() {
            return Ok(());
        }
        for (side, waiting) in &mut state.waiting {
            if *side != by {
                waiting.push(Grown { family, deltas: deltas.to_vec(), first, projected, after: None, elsewhere: false });
            }
        }
        state.wake_others(by);
        Ok(())
    }

    /// `by` replaced the family's log in the store, and holds it as it is
    /// now. Nothing stored before counts as still to take in, and every
    /// other side reads the family again at its next turn, appending
    /// nothing to it before.
    pub(crate) async fn replaced(&self, by: Option<Side>, family: FamilyId) -> Result<(), StoreError> {
        let mut state = self.0.state.lock().await;
        match self.0.store.position(family).await? {
            Some(position) => state.positions.insert(family, position),
            None => state.positions.remove(&family),
        };
        let State { waiting, replaced, .. } = &mut *state;
        for (side, waiting) in waiting {
            waiting.retain(|grown| grown.family != family);
            if *side != by {
                replaced.entry(*side).or_default().insert(family);
            }
        }
        state.wake_others(by);
        Ok(())
    }

    /// What was committed since `side`'s last turn that it doesn't hold: by
    /// another side, and by other processes for the families `follows`
    /// says this process takes in.
    pub(crate) async fn take(&self, side: Option<Side>, follows: impl Fn(FamilyId) -> bool) -> Result<Taken, StoreError> {
        let mut state = self.0.state.lock().await;
        state.waiting.entry(side).or_default();
        if let Some((_, asked)) = side.and_then(|side| state.wakes.get_mut(&side)) {
            *asked = false;
        }
        let changed = self.0.store.changed().await?;
        if changed {
            for (family, position) in self.0.store.positions().await? {
                let known = state.positions.get(&family).copied();
                if known.is_some_and(|known| known >= position) || !follows(family) {
                    continue;
                }
                let deltas = self.0.store.deltas_after(family, known.unwrap_or(-1)).await?;
                state.positions.insert(family, position);
                let grown = Grown { family, deltas, first: known.is_none(), projected: false, after: known, elsewhere: true };
                state.waiting.values_mut().for_each(|waiting| waiting.push(grown.clone()));
            }
        }
        let grown = state.waiting.get_mut(&side).map(std::mem::take).unwrap_or_default();
        let replaced = state.replaced.remove(&side).unwrap_or_default().into_iter().collect();
        Ok(Taken { changed, grown, replaced })
    }

    /// What another process stored couldn't be taken in: it's read again at
    /// the next turn.
    pub(crate) async fn put_back(&self, grown: &Grown) {
        if !grown.elsewhere {
            return;
        }
        let mut state = self.0.state.lock().await;
        match grown.after {
            Some(after) => state.positions.insert(grown.family, after),
            None => state.positions.remove(&grown.family),
        };
        self.0.store.unseen().await;
    }

    /// The end of a turn in a process with one side, which wrote under the
    /// capture lock: what the store holds now is its own, so it isn't
    /// taken in again.
    pub(crate) async fn settle(&self) -> Result<(), StoreError> {
        let mut state = self.0.state.lock().await;
        if self.0.store.changed().await? {
            state.positions = self.0.store.positions().await?;
        }
        Ok(())
    }

    /// As if this process had read none of the family yet.
    #[cfg(test)]
    pub(crate) async fn unsee(&self, family: FamilyId) {
        self.0.state.lock().await.positions.insert(family, -1);
    }
}

#[cfg(test)]
mod tests {
    use silt_log::{Author, ConvOp, Family, Op};
    use silt_store::ThreadRecord;
    use silt_types::{ActorId, ThreadId};

    use super::*;

    const FAMILY: FamilyId = FamilyId(1);
    const THREAD: ThreadId = ThreadId(1);

    /// The next delta of a log, by `actor`.
    fn next(log: &[Delta], actor: u128, title: &str) -> Delta {
        let mut family = Family::new();
        for delta in log {
            family.apply(delta.clone(), &mut HashMap::new()).expect("applies");
        }
        family.delta(
            ActorId(actor),
            THREAD,
            Author::User,
            1,
            family.thread_head(THREAD),
            Op::Conv(ConvOp::Title(title.to_owned())),
        )
    }

    async fn store() -> (tempfile::TempDir, Store) {
        let data = tempfile::tempdir().expect("temp dir");
        let store = Store::open(data.path()).await.expect("opens");
        let thread = ThreadRecord {
            id: THREAD,
            family: FAMILY,
            repo_root: data.path().to_owned(),
            repo: "example.com/repo".into(),
            created_ms: 1,
            owner: String::new(),
        };
        store.create_thread(&thread).await.expect("thread");
        (data, store)
    }

    async fn taken(hub: &LogHub, side: Side) -> Vec<Grown> {
        hub.take(Some(side), |_| true).await.expect("takes").grown
    }

    #[tokio::test]
    async fn a_replaced_log_is_read_again_by_the_other_side_before_it_appends() {
        let (_data, store) = store().await;
        let hub = LogHub::new(store.clone());
        hub.start().await.expect("starts");
        hub.join(Side::Agent).await;
        hub.join(Side::Files).await;
        let by = |side| By { side: Some(side), projected: true };
        let (said, gone) = (next(&[], 1, "said"), next(&[], 3, "gone"));
        let both = [said.clone(), gone.clone()];
        hub.commit(by(Side::Agent), FAMILY, &both, store.append_deltas(FAMILY, &both)).await.expect("commits");

        // The agent's side purges what `gone` was part of.
        store.replace_deltas(FAMILY, std::slice::from_ref(&said)).await.expect("replaces");
        hub.replaced(Some(Side::Agent), FAMILY).await.expect("notes it");

        // The files' side still holds `gone`, and what it would append
        // descends from it.
        let found = next(&both, 2, "found");
        let refused = hub
            .commit(
                by(Side::Files),
                FAMILY,
                std::slice::from_ref(&found),
                store.append_deltas(FAMILY, std::slice::from_ref(&found)),
            )
            .await;
        assert!(matches!(refused, Err(StoreError::Replaced)), "{refused:?}");
        assert_eq!(store.deltas(FAMILY).await.expect("reads"), std::slice::from_ref(&said), "nothing of it was stored");

        let taken = hub.take(Some(Side::Files), |_| true).await.expect("takes");
        assert_eq!(taken.replaced, [FAMILY]);
        assert!(taken.grown.is_empty(), "what was committed before is read with the family");
        let found = next(std::slice::from_ref(&said), 2, "found");
        hub.commit(
            by(Side::Files),
            FAMILY,
            std::slice::from_ref(&found),
            store.append_deltas(FAMILY, std::slice::from_ref(&found)),
        )
        .await
        .expect("commits once it has read the family again");
        assert!(hub.take(Some(Side::Agent), |_| true).await.expect("takes").replaced.is_empty(), "who replaced it holds it");
    }

    #[tokio::test]
    async fn a_sides_commit_waits_for_the_other_side_alone_in_the_stores_order() {
        let (_data, store) = store().await;
        let hub = LogHub::new(store.clone());
        hub.start().await.expect("starts");
        hub.join(Side::Agent).await;
        hub.join(Side::Files).await;

        let by = |side| By { side: Some(side), projected: true };
        let said = next(&[], 1, "said");
        hub.commit(
            by(Side::Agent),
            FAMILY,
            std::slice::from_ref(&said),
            store.append_deltas(FAMILY, std::slice::from_ref(&said)),
        )
        .await
        .expect("commits");
        let found = next(std::slice::from_ref(&said), 2, "found");
        hub.commit(
            by(Side::Files),
            FAMILY,
            std::slice::from_ref(&found),
            store.append_deltas(FAMILY, std::slice::from_ref(&found)),
        )
        .await
        .expect("commits");

        let for_files = taken(&hub, Side::Files).await;
        assert_eq!(for_files.iter().map(|grown| &grown.deltas[..]).collect::<Vec<_>>(), [[said.clone()]]);
        assert!(for_files[0].first && !for_files[0].elsewhere);
        let for_agent = taken(&hub, Side::Agent).await;
        assert_eq!(for_agent.iter().map(|grown| &grown.deltas[..]).collect::<Vec<_>>(), [[found.clone()]]);
        assert!(!for_agent[0].first, "its own commit told it of the family");
        assert!(taken(&hub, Side::Files).await.is_empty() && taken(&hub, Side::Agent).await.is_empty(), "once each");
        assert_eq!(store.deltas(FAMILY).await.expect("reads"), [said, found], "as the store took them");
    }

    #[tokio::test]
    async fn what_another_process_stored_reaches_every_side_once() {
        let (data, store) = store().await;
        let hub = LogHub::new(store.clone());
        hub.start().await.expect("starts");
        hub.join(Side::Agent).await;
        hub.join(Side::Files).await;
        assert!(taken(&hub, Side::Agent).await.is_empty());

        let hook = Store::open(data.path()).await.expect("another process opens it");
        let stored = next(&[], 3, "from a hook");
        hook.append_deltas(FAMILY, std::slice::from_ref(&stored)).await.expect("appends");

        // Whichever side has its turn first finds it, for both.
        let for_files = taken(&hub, Side::Files).await;
        assert_eq!(for_files.len(), 1);
        assert!(for_files[0].elsewhere && for_files[0].deltas == [stored.clone()]);
        let for_agent = taken(&hub, Side::Agent).await;
        assert!(for_agent.len() == 1 && for_agent[0].elsewhere && for_agent[0].deltas == [stored]);
        assert!(taken(&hub, Side::Files).await.is_empty() && taken(&hub, Side::Agent).await.is_empty());
    }

    #[tokio::test]
    async fn what_could_not_be_taken_in_is_handed_out_again() {
        let (data, store) = store().await;
        let hub = LogHub::new(store.clone());
        hub.start().await.expect("starts");
        let hook = Store::open(data.path()).await.expect("another process opens it");
        let stored = next(&[], 3, "from a hook");
        hook.append_deltas(FAMILY, std::slice::from_ref(&stored)).await.expect("appends");

        let first = hub.take(None, |_| true).await.expect("takes").grown;
        assert_eq!(first.len(), 1);
        hub.put_back(&first[0]).await;
        let again = hub.take(None, |_| true).await.expect("takes");
        assert!(again.changed && again.grown == first, "the same, at the next turn");
        assert!(hub.take(None, |_| true).await.expect("takes").grown.is_empty());
    }

    #[tokio::test]
    async fn a_family_not_followed_is_left_for_when_it_is() {
        let (data, store) = store().await;
        let hub = LogHub::new(store.clone());
        hub.start().await.expect("starts");
        let hook = Store::open(data.path()).await.expect("another process opens it");
        let stored = next(&[], 3, "from a hook");
        hook.append_deltas(FAMILY, std::slice::from_ref(&stored)).await.expect("appends");

        assert!(hub.take(None, |_| false).await.expect("takes").grown.is_empty());
        hook.append_deltas(FAMILY, &[next(std::slice::from_ref(&stored), 3, "more")]).await.expect("appends");
        let grown = hub.take(None, |_| true).await.expect("takes").grown;
        assert_eq!(grown.iter().map(|grown| grown.deltas.len()).sum::<usize>(), 2, "all of it since it was last read");
    }
}
