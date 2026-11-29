//! What the blob store costs: a 100 MB transcript stored, read whole and
//! read by range, and the space it takes on disk, compressed (ADR 0146).

use std::io::{Read as _, Seek as _};
use std::path::Path;
use std::time::{Duration, Instant};

use exn::{Exn, ResultExt};
use silt_store::BlobStore;

use crate::BenchError;
use crate::budgets::{BLOB_RANGE, BLOB_READ, BLOB_SIZE, BLOB_STORE, Measured};

/// Reads by range, spread over the blob, as a video's seeks are.
const RANGES: u64 = 64;
const RANGE: u64 = 256 << 10;

pub fn measure(root: &Path, transcript: &Path) -> Result<Vec<(&'static str, Measured)>, Exn<BenchError>> {
    let failed = || BenchError("cannot store the transcript as a blob".into());
    let (mut store, mut read, mut range) = (Duration::MAX, Duration::MAX, Duration::MAX);
    let mut ratio = f64::MAX;
    // The best of three, each into a store of its own.
    for run in 0..3 {
        let blobs = BlobStore::new(root.join(format!("blobs-{run}")));
        let start = Instant::now();
        let (hash, size) = blobs.put_reader(std::fs::File::open(transcript).or_raise(failed)?).or_raise(failed)?;
        store = store.min(start.elapsed());
        let on_disk = blobs.size_on_disk(hash).ok_or_else(|| crate::fail("the blob wasn't stored"))?;
        #[expect(clippy::cast_precision_loss, reason = "a ratio of sizes")]
        let stored = on_disk as f64 / size as f64;
        ratio = ratio.min(stored);

        let start = Instant::now();
        let whole = blobs.read(hash).or_raise(failed)?;
        read = read.min(start.elapsed());
        if whole.len() as u64 != size {
            return Err(crate::fail("the blob read back at another size"));
        }

        let mut blob = blobs.open(hash).or_raise(failed)?;
        let mut slowest = Duration::ZERO;
        let mut part = Vec::with_capacity(RANGE as usize);
        for at in 0..RANGES {
            let offset = (size - RANGE) / RANGES * at + at * 4099 % RANGE;
            let start = Instant::now();
            blob.seek(std::io::SeekFrom::Start(offset)).or_raise(failed)?;
            part.clear();
            (&mut blob).take(RANGE).read_to_end(&mut part).or_raise(failed)?;
            slowest = slowest.max(start.elapsed());
            if part[..] != whole[offset as usize..(offset + RANGE) as usize] {
                return Err(crate::fail("a range read back other bytes"));
            }
        }
        range = range.min(slowest);
    }
    Ok(vec![
        (BLOB_SIZE, Measured::Ratio(ratio)),
        (BLOB_STORE, Measured::Time(store)),
        (BLOB_READ, Measured::Time(read)),
        (BLOB_RANGE, Measured::Time(range)),
    ])
}
