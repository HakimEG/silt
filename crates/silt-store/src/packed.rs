//! Blobs compressed at rest: independent zstd frames of [`FRAME`] raw bytes
//! each, then a seek table, as the zstd seekable format lays it out. Any
//! zstd decodes the file whole; a reader by range decodes only the frames
//! it reads, so seeking a video costs one frame at most (ADR 0121).

use std::io::{self, Read, Seek, SeekFrom, Write};

/// Raw bytes in each frame but the last.
pub(crate) const FRAME: usize = 1 << 20;
/// zstd's fastest level: blobs are written as capture reads files.
const LEVEL: i32 = 1;

const SKIPPABLE_MAGIC: u32 = 0x184D_2A5E;
const SEEKABLE_MAGIC: u32 = 0x8F92_EAB1;
const ENTRY: usize = 8;
const FOOTER: usize = 9;
/// The skippable frame's header.
const HEADER: usize = 8;

/// Whether `packed` bytes are worth keeping over `raw` ones: at least a
/// 32nd smaller, as decoding something barely smaller costs more than it
/// saves.
pub(crate) fn saves(raw: u64, packed: u64) -> bool {
    packed < raw - raw / 32
}

/// What a blob of `frames` frames adds besides them.
pub(crate) fn table_size(frames: usize) -> u64 {
    (HEADER + frames * ENTRY + FOOTER) as u64
}

/// Writes a blob's frames as they come, then its seek table.
pub(crate) struct Packer {
    compressor: zstd::bulk::Compressor<'static>,
    sizes: Vec<(u32, u32)>,
    written: u64,
}

impl Packer {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self { compressor: zstd::bulk::Compressor::new(LEVEL)?, sizes: Vec::new(), written: 0 })
    }

    /// `raw`, at most [`FRAME`] bytes, compressed as one frame.
    pub(crate) fn compress(&mut self, raw: &[u8]) -> io::Result<Vec<u8>> {
        debug_assert!(raw.len() <= FRAME);
        self.compressor.compress(raw)
    }

    /// Writes `frame`, as [`Self::compress`] made it from `raw_len` bytes.
    pub(crate) fn write(&mut self, out: &mut impl Write, frame: &[u8], raw_len: usize) -> io::Result<()> {
        out.write_all(frame)?;
        self.sizes.push((size_u32(frame.len())?, size_u32(raw_len)?));
        self.written += frame.len() as u64;
        Ok(())
    }

    /// Writes the seek table; the file's whole length.
    pub(crate) fn finish(self, out: &mut impl Write) -> io::Result<u64> {
        let mut table = Vec::with_capacity(usize::try_from(table_size(self.sizes.len())).unwrap_or_default());
        table.extend(SKIPPABLE_MAGIC.to_le_bytes());
        table.extend(size_u32(self.sizes.len() * ENTRY + FOOTER)?.to_le_bytes());
        for (packed, raw) in &self.sizes {
            table.extend(packed.to_le_bytes());
            table.extend(raw.to_le_bytes());
        }
        table.extend(size_u32(self.sizes.len())?.to_le_bytes());
        table.push(0);
        table.extend(SEEKABLE_MAGIC.to_le_bytes());
        out.write_all(&table)?;
        Ok(self.written + table.len() as u64)
    }
}

fn size_u32(size: usize) -> io::Result<u32> {
    u32::try_from(size).map_err(|_| io::Error::other("a frame is under 4 GiB"))
}

#[derive(Debug, Clone, Copy)]
struct Frame {
    /// Where the frame starts in the file.
    at: u64,
    packed: u32,
    /// The raw offset its bytes start at.
    raw_at: u64,
    raw: u32,
}

/// A compressed blob's frames, from its seek table.
#[derive(Debug)]
pub(crate) struct Frames {
    frames: Vec<Frame>,
    len: u64,
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("a compressed blob's {what} doesn't read"))
}

impl Frames {
    /// Reads the seek table at the end of `file`, checking it accounts for
    /// the whole file.
    pub(crate) fn read(file: &mut (impl Read + Seek)) -> io::Result<Self> {
        let size = file.seek(SeekFrom::End(0))?;
        if size < (HEADER + FOOTER) as u64 {
            return Err(damaged("seek table"));
        }
        let mut footer = [0u8; FOOTER];
        file.seek(SeekFrom::End(-(FOOTER as i64)))?;
        file.read_exact(&mut footer)?;
        let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().expect("four bytes"));
        if word(&footer[5..9]) != SEEKABLE_MAGIC || footer[4] != 0 {
            return Err(damaged("seek table"));
        }
        let count = word(&footer[..4]) as usize;
        let table = table_size(count);
        if table > size {
            return Err(damaged("seek table"));
        }
        let mut entries = vec![0u8; HEADER + count * ENTRY];
        file.seek(SeekFrom::Start(size - table))?;
        file.read_exact(&mut entries)?;
        if word(&entries[..4]) != SKIPPABLE_MAGIC || u64::from(word(&entries[4..8])) != table - HEADER as u64 {
            return Err(damaged("seek table"));
        }
        let (mut frames, mut at, mut raw_at) = (Vec::with_capacity(count), 0u64, 0u64);
        for entry in entries[HEADER..].as_chunks::<ENTRY>().0 {
            let (packed, raw) = (word(&entry[..4]), word(&entry[4..]));
            frames.push(Frame { at, packed, raw_at, raw });
            at += u64::from(packed);
            raw_at += u64::from(raw);
        }
        if at + table != size {
            return Err(damaged("frames"));
        }
        Ok(Self { frames, len: raw_at })
    }
}

/// Reads a compressed blob's raw bytes, decoding a frame at a time.
pub(crate) struct Unpacker {
    frames: Frames,
    decompressor: zstd::bulk::Decompressor<'static>,
    /// The frame last decoded, and its bytes.
    decoded: Option<(usize, Vec<u8>)>,
    packed: Vec<u8>,
}

impl Unpacker {
    pub(crate) fn new(frames: Frames) -> io::Result<Self> {
        Ok(Self { frames, decompressor: zstd::bulk::Decompressor::new()?, decoded: None, packed: Vec::new() })
    }

    pub(crate) fn len(&self) -> u64 {
        self.frames.len
    }

    /// Reads raw bytes from `position` of the blob in `file` into `out`.
    pub(crate) fn read_at(&mut self, file: &mut (impl Read + Seek), position: u64, out: &mut [u8]) -> io::Result<usize> {
        if position >= self.frames.len || out.is_empty() {
            return Ok(0);
        }
        let index = self.frames.frames.partition_point(|frame| frame.raw_at + u64::from(frame.raw) <= position);
        let frame = self.frames.frames[index];
        if self.decoded.as_ref().is_none_or(|(decoded, _)| *decoded != index) {
            self.packed.resize(frame.packed as usize, 0);
            file.seek(SeekFrom::Start(frame.at))?;
            file.read_exact(&mut self.packed)?;
            let mut raw = self.decoded.take().map(|(_, bytes)| bytes).unwrap_or_default();
            raw.clear();
            raw.reserve(frame.raw as usize);
            let decoded = self.decompressor.decompress_to_buffer(&self.packed, &mut raw)?;
            if decoded != frame.raw as usize {
                return Err(damaged("frame"));
            }
            self.decoded = Some((index, raw));
        }
        let (_, raw) = self.decoded.as_ref().expect("just decoded");
        let from = usize::try_from(position - frame.raw_at).expect("within a frame");
        let taken = out.len().min(raw.len() - from);
        out[..taken].copy_from_slice(&raw[from..from + taken]);
        Ok(taken)
    }
}
