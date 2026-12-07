//! The trash and purging (ADR 0013): a deleted thread is hidden on every
//! device until it is restored, and a purged one is dropped everywhere,
//! keeping only what other threads build on.

use std::collections::HashSet;

use silt_git::Repo;
use silt_log::{Family, kept_after_purge};
use silt_sync::ClientSync;
use silt_types::{FamilyId, ThreadId};
use tracing::warn;

use silt_store::CheckoutId;

use crate::core::{Core, CoreError, RepoBases, now_ms};
use crate::protocol::ThreadSummary;

/// What happens to a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    Delete,
    Restore,
    Purge,
}

impl Lifecycle {
    fn action(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Restore => "restore",
            Self::Purge => "purge",
        }
    }
}

impl Core {
    pub(crate) async fn thread_lifecycle(&mut self, selector: &str, change: Lifecycle) -> Result<String, CoreError> {
        let thread = self.find_thread(selector)?;
        let deleted = self.deleted.contains(&thread);
        if change == Lifecycle::Purge && !deleted {
            return Err(CoreError::Invalid("delete the thread first (`silt thread delete`); purging works on the trash".into()));
        }
        if let Some(remote) = self.remote_for(thread) {
            remote
                .thread_lifecycle(thread, change.action())
                .await
                .map_err(|source| CoreError::Server { doing: "change the thread", source })?;
        }
        let short = thread.short();
        self.trash_changed.insert(thread, std::time::Instant::now());
        let done = match change {
            Lifecycle::Delete => {
                self.mark_deleted(thread, true).await?;
                format!("thread {short} is in the trash; `silt thread restore {short}` brings it back")
            }
            Lifecycle::Restore => {
                self.mark_deleted(thread, false).await?;
                format!("thread {short} is back")
            }
            Lifecycle::Purge => {
                self.drop_threads(&HashSet::from([thread])).await?;
                format!("thread {short} is purged for good")
            }
        };
        self.announce(crate::protocol::BusEvent::Threads);
        Ok(done)
    }

    pub(crate) async fn mark_deleted(&mut self, thread: ThreadId, deleted: bool) -> Result<(), CoreError> {
        let changed = if deleted { self.deleted.insert(thread) } else { self.deleted.remove(&thread) };
        if changed {
            self.store.set_thread_deleted(thread, deleted.then(now_ms)).await?;
        }
        Ok(())
    }

    /// The threads in this machine's trash.
    pub(crate) fn trash(&self) -> Vec<ThreadSummary> {
        self.summaries(|thread| self.deleted.contains(&thread))
    }

    /// Follows the server's trash: threads deleted or restored elsewhere,
    /// and threads purged for good.
    pub(crate) async fn follow_trash(
        &mut self,
        deleted: &[ThreadId],
        purged: &[ThreadId],
        listed: &HashSet<ThreadId>,
        requested: std::time::Instant,
    ) {
        let purged: HashSet<ThreadId> = purged.iter().copied().filter(|thread| self.threads.contains_key(thread)).collect();
        if !purged.is_empty()
            && let Err(error) = self.drop_threads(&purged).await
        {
            warn!(%error, "could not drop purged threads");
        }
        let deleted: HashSet<ThreadId> = deleted.iter().copied().collect();
        let known: Vec<ThreadId> = self
            .threads
            .keys()
            .copied()
            .filter(|thread| self.trash_changed.get(thread).is_none_or(|changed| *changed < requested))
            .collect();
        for thread in known {
            let result = if deleted.contains(&thread) {
                self.mark_deleted(thread, true).await
            } else if listed.contains(&thread) {
                self.mark_deleted(thread, false).await
            } else {
                Ok(())
            };
            if let Err(error) = result {
                warn!(%error, "could not follow the trash");
            }
        }
    }

    /// Forgets threads here and every delta of theirs that no remaining
    /// thread builds on.
    pub(crate) async fn drop_threads(&mut self, threads: &HashSet<ThreadId>) -> Result<(), CoreError> {
        let families: HashSet<FamilyId> =
            threads.iter().filter_map(|thread| self.threads.get(thread).map(|record| record.family)).collect();
        let checkouts: Vec<CheckoutId> = self
            .checkouts
            .values()
            .filter(|checkout| threads.contains(&checkout.record.thread))
            .map(|checkout| checkout.record.id)
            .collect();
        for checkout in checkouts {
            self.checkouts.remove(&checkout);
        }
        self.sessions.retain(|session| !threads.contains(&session.record.thread));
        self.pending.retain(|pending| !threads.contains(&pending.thread));
        for thread in threads {
            if let Some(run) = self.acp.remove(thread) {
                run.stop();
                self.announce_agent(*thread);
            }
            self.agent_runs.remove(thread);
        }
        for thread in threads {
            self.deleted.remove(thread);
            self.threads.remove(thread);
            self.personal.forget(*thread);
            self.store.remove_thread(*thread).await?;
        }
        for family in families {
            self.digests.remove(&family);
            let remaining = self.threads.values().filter(|record| record.family == family).count();
            if remaining == 0 {
                self.families.remove(&family);
                self.syncs.remove(&family);
                self.store.clear_deltas(family).await?;
                continue;
            }
            let log = self.local_log(family).to_vec();
            let keep = kept_after_purge(&log, threads);
            let kept: Vec<_> = log.into_iter().zip(keep).filter(|(_, kept)| *kept).map(|(delta, _)| delta).collect();
            self.store.replace_deltas(family, &kept).await?;
            self.log.replaced(self.side, family).await?;
            self.replace_sync(family, ClientSync::default());
            if self.families.contains_key(&family) {
                let repo = self
                    .threads
                    .values()
                    .filter(|record| record.family == family && !record.repo_root.as_os_str().is_empty())
                    .find_map(|record| Repo::discover(&record.repo_root).ok());
                let Some(repo) = repo else {
                    self.families.hold(family, crate::load::Loaded::Raw(kept), None);
                    continue;
                };
                let mut projected = Family::new();
                crate::load::apply_stored(&mut projected, kept, &mut RepoBases::new(&repo, self.store.blobs()));
                self.families.hold(
                    family,
                    crate::load::Loaded::Projected { family: Box::new(projected), covered: 0, outdated: false },
                    Some(repo.root().to_owned()),
                );
            } else {
                self.families.hold(family, crate::load::Loaded::Raw(kept), None);
            }
        }
        Ok(())
    }
}
