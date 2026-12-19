//! Stores of the shapes a backup archives, for the benchmarks of how each zstd level packs them: structured records of
//! about 150 bytes, and text of about 1.1 KiB.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use fjall::{Database, KeyspaceCreateOptions, PersistMode};

pub use crate::database::directory_size;

/// The window the archive's zstd stream is packed with
pub const WINDOW_LOG: u32 = 27;

/// The kinds of store [`build`] makes
#[derive(Clone, Copy, Debug)]
pub enum Shape {
    /// Records of about 150 bytes
    Structured,
    /// Text of about 1.1 KiB a row
    Text,
}

/// Builds a store of `rows` rows of `shape` in `dir`, compacted and with its journal gone as a backup's export is, and
/// returns how many bytes its keys and values come to. [`directory_size`] gives what it takes on disk.
pub fn build(dir: &Path, shape: Shape, rows: u64) -> Result<u64> {
    let logical = match shape {
        Shape::Structured => build_structured(dir, rows)?,
        Shape::Text => build_text(dir, rows)?,
    };
    for entry in std::fs::read_dir(dir)?.flatten() {
        if entry.path().extension().is_some_and(|e| e == "jnl") {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(logical)
}

struct CountWriter(u64);

impl Write for CountWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn xorshift(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

const VOCAB: &[&str] = &[
    "the",
    "of",
    "and",
    "to",
    "in",
    "is",
    "was",
    "for",
    "that",
    "with",
    "on",
    "as",
    "by",
    "at",
    "from",
    "this",
    "his",
    "her",
    "which",
    "not",
    "are",
    "but",
    "have",
    "has",
    "had",
    "were",
    "been",
    "their",
    "its",
    "will",
    "would",
    "there",
    "what",
    "about",
    "when",
    "make",
    "like",
    "time",
    "just",
    "know",
    "take",
    "people",
    "year",
    "your",
    "good",
    "some",
    "could",
    "them",
    "other",
    "than",
    "then",
    "into",
    "look",
    "only",
    "come",
    "over",
    "think",
    "also",
    "back",
    "after",
    "work",
    "first",
    "well",
    "even",
    "want",
    "because",
    "these",
    "give",
    "most",
    "staff",
    "member",
    "schedule",
    "event",
    "training",
    "report",
    "meeting",
    "update",
    "policy",
    "review",
    "camp",
    "session",
    "summer",
    "team",
    "volunteer",
    "program",
    "director",
    "cabin",
    "activity",
    "waterfront",
    "medical",
    "arrival",
    "departure",
    "orientation",
    "form",
];

fn build_structured(dir: &Path, rows: u64) -> Result<u64> {
    let db = Database::builder(dir).open()?;
    let ks = db.keyspace("records", KeyspaceCreateOptions::default)?;
    let mut rng = 0x243f6a8885a308d3u64;
    let mut logical = 0u64;
    let mut value = Vec::with_capacity(160);
    for i in 0..rows {
        let mut key = Vec::with_capacity(24);
        key.extend_from_slice(b"user/");
        key.extend_from_slice(&i.to_be_bytes());

        value.clear();
        for _ in 0..2 {
            value.extend_from_slice(&xorshift(&mut rng).to_le_bytes());
        }
        value.extend_from_slice(&(1_720_000_000u64 + i * 37).to_le_bytes());
        value.extend_from_slice(&((xorshift(&mut rng) % 5) as u32).to_le_bytes());
        value.extend_from_slice(&((xorshift(&mut rng) % 1000) as u32).to_le_bytes());
        let first = VOCAB[(xorshift(&mut rng) % VOCAB.len() as u64) as usize];
        let last = VOCAB[(xorshift(&mut rng) % VOCAB.len() as u64) as usize];
        value.extend_from_slice(first.as_bytes());
        value.push(b' ');
        value.extend_from_slice(last.as_bytes());
        value.extend_from_slice(b" <");
        value.extend_from_slice(first.as_bytes());
        value.push(b'.');
        value.extend_from_slice(last.as_bytes());
        value.extend_from_slice(b"@example.org> role=");
        value.extend_from_slice(VOCAB[(xorshift(&mut rng) % 8) as usize].as_bytes());
        value.extend_from_slice(b" site=main region=us-east flags=0x0000");
        logical += (key.len() + value.len()) as u64;
        ks.insert(key, value.as_slice())?;
    }
    finalize(&db, &ks)?;
    Ok(logical)
}

fn build_text(dir: &Path, rows: u64) -> Result<u64> {
    let db = Database::builder(dir).open()?;
    let ks = db.keyspace("pages", KeyspaceCreateOptions::default)?;
    let mut rng = 0x13198a2e03707344u64;
    let mut logical = 0u64;
    let mut value = String::with_capacity(1300);
    for i in 0..rows {
        let mut key = Vec::with_capacity(24);
        key.extend_from_slice(b"page/");
        key.extend_from_slice(&i.to_be_bytes());

        value.clear();
        let mut sentence_len = 0;
        while value.len() < 1100 {
            let r = xorshift(&mut rng);
            let skew = ((r % 97) * ((r >> 32) % 97) / 97) as usize;
            value.push_str(VOCAB[skew % VOCAB.len()]);
            sentence_len += 1;
            if sentence_len >= 12 {
                value.push_str(". ");
                sentence_len = 0;
            } else {
                value.push(' ');
            }
        }
        logical += (key.len() + value.len()) as u64;
        ks.insert(key, value.as_bytes())?;
    }
    finalize(&db, &ks)?;
    Ok(logical)
}

fn finalize(db: &Database, ks: &fjall::Keyspace) -> Result<()> {
    db.persist(PersistMode::SyncAll)?;
    ks.rotate_memtable_and_wait()?;
    ks.major_compact()?;
    Ok(())
}

/// How many bytes `dir` packs into as a plain tar
pub fn pack_store(dir: &Path) -> Result<u64> {
    let mut archive = tar::Builder::new(CountWriter(0));
    archive.append_dir_all(".", dir)?;
    Ok(archive.into_inner()?.0)
}

/// How many bytes `dir` packs into as a tar compressed at the zstd `level`, as a backup packs it
pub fn pack_zstd(dir: &Path, level: i32) -> Result<u64> {
    let mut encoder = zstd::stream::write::Encoder::new(CountWriter(0), level)?;
    encoder.long_distance_matching(true)?;
    encoder.window_log(WINDOW_LOG)?;
    let mut archive = tar::Builder::new(encoder);
    archive.append_dir_all(".", dir)?;
    Ok(archive.into_inner()?.finish()?.0)
}
