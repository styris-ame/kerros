//! Batched reads and writes for the work that runs over whole spaces: migrations, moves, the `shared` sweep and the
//! backup export. Each batch is bounded in bytes, so a space of any size goes through in bounded memory.

use std::collections::BTreeMap;

use fjall::{Guard, OptimisticTxDatabase, OptimisticTxKeyspace, OwnedWriteBatch, Slice};

use crate::Readable;
use crate::prefix::StoredBounds;

/// The batch budget of migrations, moves and the sweep
pub(crate) const MIGRATION_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// The batch budget of the backup export
pub(crate) const BACKUP_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// What each entry counts for on top of its bytes, for the memory a batch takes per entry whatever its size
const ENTRY_OVERHEAD: usize = 16 * 1024;

fn entry_bytes(key: &[u8], value: &[u8]) -> usize {
    key.len() + value.len() + ENTRY_OVERHEAD
}

/// Writes to one database in batches, to any number of trees. [`insert`](Self::insert) and [`remove`](Self::remove) only
/// batch a write, and [`checkpoint`](Self::checkpoint) commits the batch once it passes the budget, waiting for the
/// write buffer to drain after each commit. Nothing is committed in between, so the writes one entry makes always land
/// together.
///
/// A write through [`put`](Self::put) can be read back with [`batched`](Self::batched) until it commits, which a
/// migration target that checks every key for a collision needs. Those are kept in an ordered map per tree, counted
/// against the same budget.
pub(crate) struct BatchWriter {
    database: OptimisticTxDatabase,
    batch: OwnedWriteBatch,
    /// The writes through `put`, by tree, which join the batch when it commits
    readable: BTreeMap<String, (OptimisticTxKeyspace, BTreeMap<Slice, Slice>)>,
    bytes: usize,
    budget: usize,
}

impl BatchWriter {
    pub(crate) fn new(database: &OptimisticTxDatabase, budget: usize) -> Self {
        Self {
            database: database.clone(),
            batch: OwnedWriteBatch::with_capacity(database.inner().clone(), 1024),
            readable: BTreeMap::new(),
            bytes: 0,
            budget,
        }
    }

    /// Batches `value` under `key` in `keyspace`, in place of anything `put` batched there, so it can be read back
    /// until it commits
    pub(crate) fn put(&mut self, keyspace: &OptimisticTxKeyspace, key: Slice, value: Slice) {
        let tree = keyspace.inner().name().to_string();
        let (_, rows) = self.readable.entry(tree).or_insert_with(|| (keyspace.clone(), BTreeMap::new()));
        self.bytes += entry_bytes(&key, &value);
        if let Some(replaced) = rows.insert(key.clone(), value) {
            self.bytes -= entry_bytes(&key, &replaced);
        }
    }

    /// The value `put` batched under `key` in `keyspace`, which isn't committed yet
    pub(crate) fn batched(&self, keyspace: &OptimisticTxKeyspace, key: &[u8]) -> Option<&Slice> {
        let (_, rows) = self.readable.get(&**keyspace.inner().name())?;
        rows.get(key)
    }

    pub(crate) fn insert(&mut self, keyspace: &OptimisticTxKeyspace, key: impl Into<Slice>, value: impl Into<Slice>) {
        let (key, value) = (key.into(), value.into());
        self.bytes += entry_bytes(&key, &value);
        self.batch.insert(keyspace.inner(), key, value);
    }

    pub(crate) fn remove(&mut self, keyspace: &OptimisticTxKeyspace, key: impl Into<Slice>) {
        let key = key.into();
        self.bytes += entry_bytes(&key, &[]);
        self.batch.remove(keyspace.inner(), key);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.batch.is_empty() && self.readable.is_empty()
    }

    /// Commits what's batched once it passes the budget, and tells whether it did. Call it between entries, never in the
    /// middle of one.
    pub(crate) fn checkpoint(&mut self) -> fjall::Result<bool> {
        let full = self.bytes >= self.budget;
        if full {
            self.commit()?;
        }
        Ok(full)
    }

    /// Commits what's batched, if anything is
    pub(crate) fn commit(&mut self) -> fjall::Result<()> {
        for (keyspace, rows) in std::mem::take(&mut self.readable).into_values() {
            for (key, value) in rows {
                self.batch.insert(keyspace.inner(), key, value);
            }
        }
        if self.batch.is_empty() {
            return Ok(());
        }
        let next = OwnedWriteBatch::with_capacity(self.database.inner().clone(), 1024);
        std::mem::replace(&mut self.batch, next).commit()?;
        self.bytes = 0;
        crate::wait_for_write_buffer(self.database.inner());
        Ok(())
    }
}

/// The entries of `keyspace` in `range`, in key order, read through `tx` until they pass `budget` bytes. It always
/// reads one entry when there is one, so a batch of large entries still makes progress.
pub(crate) fn read_batch(
    tx: &impl Readable,
    database: &OptimisticTxDatabase,
    keyspace: &OptimisticTxKeyspace,
    range: &StoredBounds,
    budget: usize,
) -> fjall::Result<Vec<(Slice, Slice)>> {
    let mut entries = Vec::new();
    let mut bytes = 0;
    for guard in tx.range(database, keyspace, range.clone()) {
        let (key, value) = guard.into_inner()?;
        bytes += entry_bytes(&key, &value);
        entries.push((key, value));
        if bytes >= budget {
            break;
        }
    }
    Ok(entries)
}

/// Moves `range` past `last`, the last key a batch read, and tells whether anything is left in it. Only the next key
/// is read, so a large value isn't.
pub(crate) fn advance(
    tx: &impl Readable,
    database: &OptimisticTxDatabase,
    keyspace: &OptimisticTxKeyspace,
    range: &mut StoredBounds,
    last: &[u8],
) -> fjall::Result<bool> {
    range.0 = std::ops::Bound::Excluded(last.to_vec());
    Ok(tx.range(database, keyspace, range.clone()).next().map(Guard::key).transpose()?.is_some())
}

/// Removes every entry of `keyspace` in `range`, a batch of keys at a time without reading their values, and returns
/// how many it removed
pub(crate) fn remove_range(
    database: &OptimisticTxDatabase,
    keyspace: &OptimisticTxKeyspace,
    mut range: StoredBounds,
) -> fjall::Result<u64> {
    let mut writer = BatchWriter::new(database, MIGRATION_BATCH_BYTES);
    let mut removed = 0;
    loop {
        let mut keys = Vec::new();
        let mut bytes = 0;
        for guard in database.read_tx().range(database, keyspace, range.clone()) {
            let key = guard.key()?;
            bytes += entry_bytes(&key, &[]);
            keys.push(key);
            if bytes >= MIGRATION_BATCH_BYTES {
                break;
            }
        }
        let Some(last) = keys.last() else {
            return Ok(removed);
        };
        range.0 = std::ops::Bound::Excluded(last.to_vec());
        removed += keys.len() as u64;
        for key in keys {
            writer.remove(keyspace, key);
        }
        writer.commit()?;
    }
}
