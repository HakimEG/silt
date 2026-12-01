//! What the walk of a folder for untracked files last found in each of its
//! directories, shared by every thread there, so a daemon that starts again
//! reads only the directories that changed meanwhile (ADR 0158). The
//! records are `silt-git`'s, each checked against the disk before it's used.

use std::path::Path;

use crate::{ROWS_PER_INSERT, Store, StoreError};

impl Store {
    /// Every directory's record stored for `folder`.
    pub async fn folder_dirs(&self, folder: &Path) -> Result<Vec<(String, Vec<u8>)>, StoreError> {
        let folder = folder.to_string_lossy();
        let rows = sqlx::query!(r#"SELECT dir, walked FROM folder_dirs WHERE folder = ?"#, folder).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|row| (row.dir, row.walked)).collect())
    }

    /// Stores each directory's record of `folder`, or forgets the directory
    /// when it has none.
    pub async fn put_folder_dirs(&self, folder: &Path, dirs: &[(String, Option<Vec<u8>>)]) -> Result<(), StoreError> {
        if dirs.is_empty() {
            return Ok(());
        }
        let folder = folder.to_string_lossy();
        let (kept, gone): (Vec<_>, Vec<_>) = dirs.iter().partition(|(_, walked)| walked.is_some());
        let mut tx = self.write_transaction().await?;
        for batch in kept.chunks(ROWS_PER_INSERT) {
            // Built at runtime: sqlx's macros take a fixed number of values.
            let mut insert = sqlx::QueryBuilder::new("INSERT OR REPLACE INTO folder_dirs (folder, dir, walked) ");
            insert.push_values(batch, |mut values, (dir, walked)| {
                values.push_bind(folder.as_ref()).push_bind(dir.as_str()).push_bind(walked.as_deref());
            });
            insert.build().execute(&mut *tx).await?;
        }
        for (dir, _) in gone {
            sqlx::query!("DELETE FROM folder_dirs WHERE folder = ? AND dir = ?", folder, dir).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
