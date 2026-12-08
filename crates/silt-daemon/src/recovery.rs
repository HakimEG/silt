//! Recovery forks (ADR 0009). When this machine's history of a family
//! differs from the server's, as after restoring Silt's data from an old
//! backup, the server's history wins. The local work moves into a
//! recovery thread forked from the server's version, so nothing is lost.

use std::collections::{BTreeMap, HashSet};

use silt_checkout::Bridge;
use silt_log::{ConvOp, Delta, Family, LogError, Op};
use silt_sync::ClientSync;
use silt_types::{ActorId, DeltaId, FamilyId, ThreadId};
use tracing::warn;

use silt_store::CheckoutId;

use std::time::{Duration, Instant};

use crate::core::{Core, CoreError, Event, RepoBases};

/// How long before a recovery that didn't happen, as with the server out
/// of reach, is asked for again.
const RECOVER_AGAIN: Duration = Duration::from_secs(60);

impl Core {
    pub(crate) async fn recover_diverged(&mut self, family_id: FamilyId) -> Result<(), CoreError> {
        let Some(family) = self.families.get(&family_id) else {
            return Ok(());
        };
        let repo = self.family_repo(family_id)?;
        // The threads with local work: those checked out or recording here,
        // with their own conversation as this machine has it.
        let threads: HashSet<ThreadId> = self
            .checkouts
            .values()
            .filter(|checkout| checkout.family == family_id)
            .map(|checkout| checkout.record.thread)
            .chain(self.sessions.iter().filter(|session| session.family == family_id).map(|session| session.record.thread))
            .collect();
        let conversations: BTreeMap<ThreadId, Vec<Delta>> =
            threads.iter().map(|thread| (*thread, family.conversation(*thread).cloned().collect())).collect();

        // The server's version is fetched and projected before anything
        // here changes, so a failure leaves this machine's history intact.
        let fetched = self.fetch_family(family_id).await?;
        let mut replacement = Family::new();
        let mut kept = Vec::new();
        for (_, delta) in &fetched {
            match replacement.apply(delta.clone(), &mut RepoBases::new(&repo, self.store.blobs())) {
                Ok(_) => kept.push(delta.clone()),
                Err(LogError::MissingBase(base)) => {
                    return Err(CoreError::Invalid(format!(
                        "the server's version needs the {base}, which this machine lacks; fetch origin and try again"
                    )));
                }
                Err(error) => warn!(%error, id = %delta.span.first(), "skipping a delta from the server that can't apply here"),
            }
        }
        self.store.replace_deltas(family_id, &kept).await?;
        self.log.replaced(self.side, family_id).await?;
        let last = fetched.last().map(|(seq, delta)| (*seq, delta.span.first()));
        let sync = ClientSync::new(None, kept.len() as u64, last.map_or(0, |(seq, _)| seq), last.map(|(_, id)| id), 0);
        self.replace_sync(family_id, sync);
        self.families.insert(family_id, replacement);
        self.digests.remove(&family_id);

        for (thread, conversation) in conversations {
            let recovery = self.fork_thread(thread).await?;
            self.register_recovery(recovery, thread).await?;
            let server_ids: HashSet<DeltaId> = self.families[&family_id].log().iter().map(|delta| delta.span.first()).collect();
            for delta in conversation.iter().filter(|delta| !server_ids.contains(&delta.span.first())) {
                if let Op::Conv(op) = &delta.op
                    && !matches!(op, ConvOp::SessionStarted { .. } | ConvOp::SessionDir { .. })
                {
                    self.append_conv(family_id, recovery, delta.author.clone(), op.clone()).await?;
                }
            }
            self.move_work(thread, recovery).await?;
            let note = format!(
                "thread {thread} differed from the server's copy (was Silt's data here restored from a backup?); \
                 the server's version is kept and the work from this machine continues in recovery thread {recovery}"
            );
            warn!("{note}");
            self.notify(recovery, format!("Silt: {note}.")).await;
            self.recoveries.push(note);
            self.recovered.push(silt_proto::view::RecoveryView {
                thread: thread.to_string(),
                recovery: recovery.to_string(),
                time_ms: crate::core::now_ms(),
            });
        }
        Ok(())
    }

    /// Recovers the family in a turn of its own, as when a push collides
    /// with the server's history. A checkout's change was refused because
    /// the log holds deltas of the checkout's own actor that it never
    /// wrote: Silt's data here is from a backup older than them, and they
    /// were pulled before anything new was written here, so nothing
    /// collided for the server to refuse. Without this the checkout could
    /// record nothing more.
    pub(crate) fn recover_later(&mut self, family: FamilyId) {
        if self.recovering.get(&family).is_some_and(|asked| asked.elapsed() < RECOVER_AGAIN) {
            return;
        }
        self.recovering.insert(family, Instant::now());
        let job: crate::sides::Job = Box::new(move |core| {
            Box::pin(async move {
                if let Err(error) = core.recover_diverged(family).await {
                    warn!(%error, %family, "could not recover a family whose checkout is older than its log");
                }
            })
        });
        // The agent's side syncs, and so recovers; it holds the family first.
        let events = match (self.side, &self.other) {
            (Some(crate::log_hub::Side::Files), Some(agents)) => agents.events(),
            _ => &self.events,
        };
        let _ = events.send(Event::JobFor { family, job });
    }

    /// Moves `from`'s checkouts and sessions here to `to`, with fresh actors,
    /// and records what is on disk as `to`'s changes.
    async fn move_work(&mut self, from: ThreadId, to: ThreadId) -> Result<(), CoreError> {
        let moved: HashSet<CheckoutId> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.record.thread == from).map(|(id, _)| *id).collect();
        for session in &mut self.sessions {
            if session.record.thread == from || moved.contains(&session.record.checkout_id) {
                session.record.thread = to;
            }
        }
        let family = self.threads.get(&to).map(|record| record.family);
        // The checkouts are the files' side's to move, once it has read the
        // family as the server had it.
        self.send_files(move |files| {
            Box::pin(async move {
                if let Err(error) = files.move_checkouts(family, from, to).await {
                    warn!(%error, %from, %to, "could not move a thread's checkouts to its recovery");
                }
            })
        })
        .await;
        Ok(())
    }

    async fn move_checkouts(&mut self, family: Option<FamilyId>, from: ThreadId, to: ThreadId) -> Result<(), CoreError> {
        if let (Some(family), Some(_)) = (family, self.side) {
            self.reload_family(family).await?;
        }
        let ids: Vec<CheckoutId> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.record.thread == from).map(|(id, _)| *id).collect();
        for id in ids {
            let actor = ActorId(uuid::Uuid::new_v4().as_u128());
            self.store.move_checkout(id, to).await?;
            self.store.rebind_checkout(id, to, actor).await?;
            let checkout = self.checkouts.get_mut(&id).expect("listed above");
            checkout.record.thread = to;
            checkout.record.actor = actor;
            checkout.bridge = Bridge::new(actor, to, BTreeMap::new());
            self.rescan(id).await?;
        }
        Ok(())
    }
}
