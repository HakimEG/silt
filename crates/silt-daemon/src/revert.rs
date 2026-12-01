//! Reverting a thread to one of its turns (ADR 0029): the files go back to
//! how that turn left them, recorded as new changes, and the turns after it
//! are marked rewound rather than deleted.

use std::path::Path;

use silt_log::{Author, ConvOp, FileView, Op};
use silt_proto::view::{Unrestorable, Unrestored};
use silt_types::{BlobHash, DeltaId, FamilyId, ThreadId};

use crate::core::{Core, CoreError};
use crate::disk;
use crate::protocol::Reverted;
use crate::views::FileChange;

impl Core {
    pub(crate) async fn revert(&mut self, selector: Option<&str>, cwd: &Path, turn: usize) -> Result<Reverted, CoreError> {
        let thread = self.thread_at(selector, cwd)?;
        self.ensure_writer(thread)?;
        if self.agent_live(thread) {
            return Err(CoreError::Invalid("an agent is working in this thread; stop it before reverting".into()));
        }
        let end = self.turn_end(thread, turn).ok_or_else(|| CoreError::Invalid(format!("the thread has no turn {turn}")))?;
        let family_id = self.threads[&thread].family;
        let to = last_conversation_before(&self.families[&family_id].log()[..end], thread)
            .ok_or_else(|| CoreError::Invalid(format!("turn {turn} has no conversation to go back to")))?;
        let (checkout_id, root) = self.checkout_for_agent(thread).await?;
        let (files, unrestored) = self.write_turn_files(thread, turn, &root).await?;
        self.ingest_paths(checkout_id, files.iter().map(|path| root.join(path)).collect()).await?;
        self.append_conv(family_id, thread, Author::User, ConvOp::Rewound { to }).await?;
        Ok(Reverted { thread: thread.to_string(), turn, files, unrestored })
    }

    /// The files reverting to `turn` would leave as they are, as they were
    /// never read then, or no one kept that version: what revert's
    /// confirmation names (ADR 0146).
    pub(crate) fn unrestorable(&self, selector: Option<&str>, cwd: &Path, turn: usize) -> Result<Vec<Unrestored>, CoreError> {
        let thread = self.thread_at(selector, cwd)?;
        let changes =
            self.since_turn(thread, turn).ok_or_else(|| CoreError::Invalid(format!("the thread has no turn {turn}")))?;
        Ok(changes
            .into_iter()
            .filter(|change| change.new_path.is_some())
            .filter_map(|change| {
                let path = change.path().to_owned();
                if let Some(unread) = change.new_unrecorded {
                    return Some(Unrestored { path, size: Some(unread.size), why: Unrestorable::Unrecorded });
                }
                let lost = self.not_kept_file([change.new_blob])?;
                Some(Unrestored { path, size: lost.size, why: Unrestorable::NotKept })
            })
            .collect())
    }

    /// How the files differ between the thread now and as turn `turn` left
    /// them, from now to then.
    fn since_turn(&self, thread: ThreadId, turn: usize) -> Option<Vec<FileChange>> {
        let family_id = self.threads[&thread].family;
        let point = self.turn_point(thread, turn)?;
        let family = &self.families[&family_id];
        let now = family.graph().version_vector(&family.thread_head(thread));
        let then = family.graph().version_vector(&point);
        Some(self.changes(family_id, &now, &then))
    }

    /// Writes into the checkout at `root` the files as turn `turn` left
    /// them, where they differ from now. Returns the paths it touched, and
    /// those it couldn't write, left as they are, rather than stopping at
    /// the first (ADR 0146).
    async fn write_turn_files(
        &mut self,
        thread: ThreadId,
        turn: usize,
        root: &Path,
    ) -> Result<(Vec<String>, Vec<Unrestored>), CoreError> {
        let family_id = self.threads[&thread].family;
        let changes = self.since_turn(thread, turn).expect("the turn was found");
        let then = {
            let family = &self.families[&family_id];
            family.graph().version_vector(&self.turn_point(thread, turn).expect("the turn was found"))
        };
        let (mut touched, mut unrestored) = (Vec::new(), Vec::new());
        for change in changes {
            let current = change.old_path.as_deref().map(|path| disk::stat(root, path)).transpose()?.flatten();
            if let Some(new_path) = &change.new_path {
                let view = change.inode.and_then(|inode| self.families[&family_id].file_at(inode, &then));
                let bytes = match self.worktree_bytes(family_id, root, new_path, view).await? {
                    Ok(bytes) => bytes,
                    Err(left) => {
                        unrestored.push(Unrestored { path: new_path.clone(), size: left.size, why: left.why });
                        continue;
                    }
                };
                let executable = current.is_some_and(|(_, _, executable)| executable);
                disk::replace(root, new_path, &mut bytes.as_slice(), executable, |_| true)?;
                touched.push(new_path.clone());
            }
            if let Some(old_path) = change.old_path.filter(|old| Some(old) != change.new_path.as_ref()) {
                disk::remove(root, &old_path)?;
                touched.push(old_path);
            }
        }
        Ok((touched, unrestored))
    }

    /// A file's content as the checkout at `root` writes it on disk, or why
    /// it can't be.
    async fn worktree_bytes(
        &self,
        family_id: FamilyId,
        root: &Path,
        path: &str,
        view: Option<FileView>,
    ) -> Result<Result<Vec<u8>, Left>, CoreError> {
        // Any checkout at `root` reads git the same way, whichever thread's.
        let checkout = self.checkouts.values().find(|checkout| checkout.record.path == root).expect("checked out above");
        let repo = &checkout.repo;
        let fetched = |hash: BlobHash, got: Result<Vec<u8>, CoreError>| {
            got.map_err(|error| match self.store.blobs().not_kept(hash) {
                Some(note) => Left { size: note.size, why: Unrestorable::NotKept },
                None => {
                    tracing::warn!(%path, %error, "revert couldn't write a file back");
                    Left { size: self.store.blobs().size(hash), why: Unrestorable::Missing }
                }
            })
        };
        Ok(match view {
            Some(FileView::Text(text)) => Ok(repo.filters()?.to_worktree(path, text.as_bytes())?),
            Some(FileView::GitText(oid)) => Ok(repo.filters()?.to_worktree(path, &repo.blob(oid)?)?),
            Some(FileView::TextBlob(hash)) => match fetched(hash, self.blob(family_id, hash).await) {
                Ok(text) => Ok(repo.filters()?.to_worktree(path, &text)?),
                Err(left) => Err(left),
            },
            Some(FileView::Blob(hash)) => fetched(hash, self.blob(family_id, hash).await),
            Some(FileView::Unrecorded { size }) => Err(Left { size: Some(size), why: Unrestorable::Unrecorded }),
            None => Ok(Vec::new()),
        })
    }
}

/// Why a file was left as it is.
struct Left {
    size: Option<u64>,
    why: Unrestorable,
}

/// The thread's last conversation delta in `log`, which a revert keeps.
fn last_conversation_before(log: &[silt_log::Delta], thread: ThreadId) -> Option<DeltaId> {
    log.iter().rev().find(|delta| delta.thread == thread && matches!(delta.op, Op::Conv(_))).map(|delta| delta.span.last())
}
