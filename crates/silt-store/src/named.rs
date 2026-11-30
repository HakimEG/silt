//! Which blobs the stored deltas name, for sweeping those nothing does.

use std::collections::{HashMap, HashSet};

use silt_log::{Content, Op};
use silt_types::{BlobHash, FamilyId};

use crate::{Store, StoreError, StoredDeltas, chunks};

impl Store {
    /// Those of `candidates` a stored delta of any family names: as the
    /// blob it carries ([`silt_log::Delta::blob`]), or as a hash written
    /// out in any of its text, as conversation records, artifacts, previews
    /// and page data name theirs. Decoded on a blocking thread, a family at
    /// a time; a delta that can't be decoded fails it all, so a sweep keeps
    /// everything rather than guess.
    pub async fn named_among(&self, candidates: HashSet<BlobHash>) -> Result<HashSet<BlobHash>, StoreError> {
        let mut candidates = std::sync::Arc::new(candidates);
        let mut named = HashSet::new();
        for family in self.families().await? {
            let stored = self.stored_deltas(family).await?;
            let among = std::sync::Arc::clone(&candidates);
            let found =
                tokio::task::spawn_blocking(move || stored.named_among(&among)).await.map_err(std::io::Error::other)??;
            if !found.is_empty() {
                named.extend(found);
                let left: HashSet<BlobHash> = candidates.difference(&named).copied().collect();
                if left.is_empty() {
                    break;
                }
                candidates = std::sync::Arc::new(left);
            }
        }
        Ok(named)
    }
}

/// How the stored deltas name a blob, for eviction (ADR 0155).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Naming {
    /// The families whose deltas name it.
    pub families: HashSet<FamilyId>,
    /// Whether every delta naming it names it as a binary file's content
    /// (`Content::Blob`), the bytes reads fetch again from the server when
    /// they're gone. A text base, an attachment, or a hash written out in
    /// any text is something else.
    pub only_as_file: bool,
}

impl Store {
    /// How the stored deltas of every family name each of `candidates` that
    /// any names. A delta that can't be decoded fails it all, so eviction
    /// keeps everything rather than guess.
    pub async fn naming(&self, candidates: HashSet<BlobHash>) -> Result<HashMap<BlobHash, Naming>, StoreError> {
        let candidates = std::sync::Arc::new(candidates);
        let mut naming: HashMap<BlobHash, Naming> = HashMap::new();
        for family in self.families().await? {
            let stored = self.stored_deltas(family).await?;
            let among = std::sync::Arc::clone(&candidates);
            let found =
                tokio::task::spawn_blocking(move || stored.naming(&among)).await.map_err(std::io::Error::other)??;
            for (hash, only_as_file) in found {
                let named = naming.entry(hash).or_insert_with(|| Naming { only_as_file: true, ..Naming::default() });
                named.families.insert(family);
                named.only_as_file &= only_as_file;
            }
        }
        Ok(naming)
    }
}

impl StoredDeltas {
    /// Those of `candidates` these deltas name, each with whether only as a
    /// binary file's content.
    fn naming(&self, candidates: &HashSet<BlobHash>) -> Result<HashMap<BlobHash, bool>, StoreError> {
        let mut found: HashMap<BlobHash, bool> = HashMap::new();
        let mut look = |format: i64, data: &[u8]| -> Result<(), StoreError> {
            let delta = silt_log::decode_stored(format, data)?;
            if let Some(hash) = delta.blob()
                && candidates.contains(&hash)
            {
                let as_file = matches!(
                    delta.op,
                    Op::Create { content: Content::Blob(_), .. } | Op::SetContent { content: Content::Blob(_), .. }
                );
                *found.entry(hash).or_insert(true) &= as_file;
            }
            let mut written = HashSet::new();
            hex_hashes_among(data, candidates, &mut written);
            for hash in written {
                found.insert(hash, false);
            }
            Ok(())
        };
        for chunk in &self.chunks {
            let packed = chunks::decode(chunk.codec, &chunk.data)?;
            for (format, data) in chunks::unpack(&packed)? {
                look(format, data)?;
            }
        }
        for (format, data) in &self.rows {
            look(*format, data)?;
        }
        Ok(found)
    }


    /// Those of `candidates` these deltas name, the whole of each chunk read.
    fn named_among(&self, candidates: &HashSet<BlobHash>) -> Result<HashSet<BlobHash>, StoreError> {
        let mut found = HashSet::new();
        let mut look = |format: i64, data: &[u8]| -> Result<(), StoreError> {
            if let Some(hash) = silt_log::decode_stored(format, data)?.blob()
                && candidates.contains(&hash)
            {
                found.insert(hash);
            }
            hex_hashes_among(data, candidates, &mut found);
            Ok(())
        };
        for chunk in &self.chunks {
            let packed = chunks::decode(chunk.codec, &chunk.data)?;
            for (format, data) in chunks::unpack(&packed)? {
                look(format, data)?;
            }
        }
        for (format, data) in &self.rows {
            look(*format, data)?;
        }
        Ok(found)
    }
}

/// Adds to `found` those of `candidates` written out in `bytes` as hex. A
/// stored delta keeps its strings as they are, so this finds a hash in any
/// of them; every 64 digits of a longer run count, as a name may run on
/// from a hash in more digits.
pub(crate) fn hex_hashes_among(bytes: &[u8], candidates: &HashSet<BlobHash>, found: &mut HashSet<BlobHash>) {
    const DIGITS: usize = 64;
    let mut start = 0;
    while start < bytes.len() {
        if !bytes[start].is_ascii_hexdigit() {
            start += 1;
            continue;
        }
        let end = bytes[start..].iter().position(|byte| !byte.is_ascii_hexdigit()).map_or(bytes.len(), |len| start + len);
        if end - start >= DIGITS {
            for window in bytes[start..end].windows(DIGITS) {
                let mut hash = [0u8; 32];
                for (byte, pair) in hash.iter_mut().zip(window.as_chunks::<2>().0) {
                    *byte = (digit(pair[0]) << 4) | digit(pair[1]);
                }
                let hash = BlobHash(hash);
                if candidates.contains(&hash) {
                    found.insert(hash);
                }
            }
        }
        start = end;
    }
}

fn digit(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        _ => byte - b'A' + 10,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hash_is_found_written_out_anywhere_in_any_case() {
        let named = BlobHash([0xab; 32]);
        let other = BlobHash([0x01; 32]);
        let candidates = HashSet::from([named, other]);
        let mut found = HashSet::new();
        let line = format!(r#"{{"stored":{{"blob":"{named}"}}}}"#);
        hex_hashes_among(line.as_bytes(), &candidates, &mut found);
        assert_eq!(found, HashSet::from([named]));

        let mut found = HashSet::new();
        let run_on = format!("prompt/cafe{}beef.png", other.to_string().to_uppercase());
        hex_hashes_among(run_on.as_bytes(), &candidates, &mut found);
        assert_eq!(found, HashSet::from([other]));

        let mut found = HashSet::new();
        hex_hashes_among(&named.to_string().as_bytes()[..63], &candidates, &mut found);
        assert!(found.is_empty(), "63 digits name nothing");
    }
}
