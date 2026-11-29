//! What capture last found at each path of a folder, shared by every
//! thread there (#333), so a new thread in a folder Silt has seen doesn't
//! read what's unchanged.

use std::collections::HashMap;
use std::path::Path;

use silt_os::FileStat;
use silt_types::{BlobHash, GitOid};

use crate::{ROWS_PER_INSERT, Store, StoreError};

/// One path's row: the stat it was found with, and what its bytes were.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderFile {
    pub stat: FileStat,
    /// BLAKE3 of the bytes on disk.
    pub hash: Option<BlobHash>,
    /// The git object the bytes equal, as git stores them.
    pub oid: Option<GitOid>,
    /// When the stat was taken.
    pub observed_ns: i64,
}

impl FolderFile {
    /// Whether the row still says what's at the path, found with `stat`:
    /// the same stat, and a mtime before the row was observed, since a
    /// file written again within its filesystem's resolution keeps its
    /// stat (git's racy rule). Some keep times to 2 s, so the mtime must be
    /// before by that much.
    pub fn holds_for(&self, stat: &FileStat) -> bool {
        self.stat == *stat && self.stat.mtime_ns != 0 && self.stat.mtime_ns < self.observed_ns - RACY_NS
    }
}

/// The coarsest file times a filesystem keeps: FAT's 2 s.
const RACY_NS: i64 = 2_000_000_000;

/// Whether a row still holds for the stat it's being replaced with, as
/// [`FolderFile::holds_for`] says.
const HELD: &str = "(folder_files.size = excluded.size AND folder_files.mtime_ns = excluded.mtime_ns
    AND folder_files.ctime_ns = excluded.ctime_ns AND folder_files.ino = excluded.ino
    AND folder_files.mode = excluded.mode AND folder_files.mtime_ns <> 0
    AND folder_files.mtime_ns < folder_files.written_ns - 2000000000)";

impl Store {
    /// Every row recorded for `folder`.
    pub async fn folder_files(&self, folder: &Path) -> Result<HashMap<String, FolderFile>, StoreError> {
        let folder = folder.to_string_lossy();
        let rows = sqlx::query!(
            r#"SELECT path, size, mtime_ns, ctime_ns, ino, mode, hash, oid, written_ns FROM folder_files WHERE folder = ?"#,
            folder
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let hash = row.hash.map(|hash| hash.try_into().map(BlobHash)).transpose();
                let oid = row.oid.map(|oid| oid.try_into().map(GitOid)).transpose();
                let (Ok(hash), Ok(oid)) = (hash, oid) else {
                    return Err(StoreError::Corrupt { what: "folder file" });
                };
                let stat = FileStat {
                    size: u64::try_from(row.size).unwrap_or_default(),
                    mtime_ns: row.mtime_ns,
                    ctime_ns: row.ctime_ns,
                    ino: u64::from_ne_bytes(row.ino.to_ne_bytes()),
                    mode: u32::try_from(row.mode).unwrap_or_default(),
                };
                Ok((row.path, FolderFile { stat, hash, oid, observed_ns: row.written_ns }))
            })
            .collect()
    }

    /// Records what was found at `files` of `folder`. What a row knew and
    /// this one doesn't is kept while it still holds: a hash found by
    /// capture and an oid found by git describe the same bytes.
    pub async fn put_folder_files(&self, folder: &Path, files: &[(&str, FolderFile)]) -> Result<(), StoreError> {
        if files.is_empty() {
            return Ok(());
        }
        let folder = folder.to_string_lossy();
        let mut tx = self.write_transaction().await?;
        for batch in files.chunks(ROWS_PER_INSERT) {
            // Built at runtime: sqlx's macros take a fixed number of values.
            let mut insert = sqlx::QueryBuilder::new(
                "INSERT INTO folder_files (folder, path, size, mtime_ns, ctime_ns, ino, mode, hash, oid, written_ns) ",
            );
            insert.push_values(batch, |mut values, (path, file)| {
                values
                    .push_bind(folder.as_ref())
                    .push_bind(*path)
                    .push_bind(i64::try_from(file.stat.size).unwrap_or(i64::MAX))
                    .push_bind(file.stat.mtime_ns)
                    .push_bind(file.stat.ctime_ns)
                    .push_bind(i64::from_ne_bytes(file.stat.ino.to_ne_bytes()))
                    .push_bind(i64::from(file.stat.mode))
                    .push_bind(file.hash.map(|hash| hash.0.to_vec()))
                    .push_bind(file.oid.map(|oid| oid.0.to_vec()))
                    .push_bind(file.observed_ns);
            });
            insert.push(format!(
                " ON CONFLICT (folder, path) DO UPDATE SET
                    hash = COALESCE(excluded.hash, CASE WHEN {HELD} THEN folder_files.hash END),
                    oid = COALESCE(excluded.oid, CASE WHEN {HELD} THEN folder_files.oid END),
                    size = excluded.size, mtime_ns = excluded.mtime_ns, ctime_ns = excluded.ctime_ns,
                    ino = excluded.ino, mode = excluded.mode, written_ns = excluded.written_ns"
            ));
            insert.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Forgets `paths` of `folder`, gone from it.
    pub async fn forget_folder_files(&self, folder: &Path, paths: &[&str]) -> Result<(), StoreError> {
        if paths.is_empty() {
            return Ok(());
        }
        let folder = folder.to_string_lossy();
        let mut tx = self.write_transaction().await?;
        for path in paths {
            sqlx::query!("DELETE FROM folder_files WHERE folder = ? AND path = ?", folder, path).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
