//! How many rows and bytes each space in `shared` holds, estimated from its tables' metadata without counting rows.
//!
//! Every key in `shared` starts with its space's id, so a table's key range says which spaces it can hold. A table holding one
//! space is attributed to it whole. A table spanning several has each space assigned an id in it probed, reading at
//! most [`PROBE_CAP`] entries: one that ends under the cap gets its exact count, and the rest of the table's items are
//! split evenly among the spaces that reached it, which are the large ones at the table's edges. Bytes follow items in
//! proportion. A value kept in a blob file counts its size there: a probe adds up the sizes its space's pointers give,
//! and the spaces that reached the cap split the rest of the table's by what their probes found. Memtables are left
//! out, so the estimate covers flushed data only, and like fjall's own figures it counts removed rows and old values
//! until compaction drops them. A blob file's bytes no table points to any more are counted by no space.
//!
//! The table metadata and `Table::range` are lsm-tree's `#[doc(hidden)]` API, and fjall only hands out a keyspace's
//! lsm-tree through its hidden `tree` field, so everything touching either stays here. If an upgrade removes them,
//! [`estimate_shared`] returns `None` until it's rewritten, and the callers fall back.

use std::collections::{BTreeSet, HashMap};
use std::iter::Sum;
use std::ops::Bound;

use anyhow::Context;
use fjall::{AbstractTree, OptimisticTxKeyspace, Slice};

use crate::meta::{Meta, SHARED_TREE};
use crate::space::RawSpace;

/// The most entries a probe reads from one table for one space
const PROBE_CAP: u64 = 256;

/// What lsm-tree stores as the type of an entry that points to a value in a blob file
const POINTER: u8 = 4;

/// Estimated rows and bytes of a space, from its storage's table metadata
///
/// Covers flushed data only, including removed rows and old values until compaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceEstimate {
    /// Estimated row count
    pub items: u64,
    /// Estimated size in bytes
    pub bytes: u64,
}

impl Sum for SpaceEstimate {
    fn sum<I: Iterator<Item = Self>>(estimates: I) -> Self {
        estimates.fold(Self::default(), |total, estimate| Self {
            items: total.items + estimate.items,
            bytes: total.bytes + estimate.bytes,
        })
    }
}

impl RawSpace {
    /// The space's estimate, or `None` when there's none, which is logged
    pub(crate) fn estimate(&self) -> Option<SpaceEstimate> {
        if self.is_absent() {
            return Some(SpaceEstimate::default());
        }
        if self.tree() != SHARED_TREE {
            return Some(tree_estimate(self.keyspace()));
        }
        let meta = Meta::load(&self.database)
            .inspect_err(|error| log::warn!("Reading which spaces `{SHARED_TREE}` holds failed: {error:#}"))
            .ok()?;
        let estimates = estimate_shared(self.keyspace(), &meta.ids_in(SHARED_TREE), Some(self.id()))?;
        Some(estimates.get(&self.id()).copied().unwrap_or_default())
    }
}

/// The figures of a storage of a space's own, all of which is that space's
pub(crate) fn tree_estimate(tree: &OptimisticTxKeyspace) -> SpaceEstimate {
    let tree = tree.inner();
    SpaceEstimate {
        items: tree.approximate_len() as u64,
        bytes: tree.disk_space(),
    }
}

/// The estimate of every space in `shared` by id, or of only the space `only` when it's given, which skips the tables
/// that can't hold it. `assigned` is every id a space has there, since ids no space has are never probed. `None` when
/// the tables can't be read, which is logged.
pub(crate) fn estimate_shared(
    shared: &OptimisticTxKeyspace,
    assigned: &BTreeSet<u16>,
    only: Option<u16>,
) -> Option<HashMap<u16, SpaceEstimate>> {
    estimate(shared, assigned, only)
        .inspect_err(|error| log::warn!("Estimating the spaces in `{}` failed: {error:#}", shared.inner().name()))
        .ok()
}

fn estimate(
    shared: &OptimisticTxKeyspace,
    assigned: &BTreeSet<u16>,
    only: Option<u16>,
) -> anyhow::Result<HashMap<u16, SpaceEstimate>> {
    let mut estimates: HashMap<u16, SpaceEstimate> = HashMap::new();
    let version = shared.inner().tree.current_version();
    for table in version.iter_tables() {
        let meta = &table.metadata;
        let ids = id_of(meta.key_range.min())..=id_of(meta.key_range.max());
        if only.is_some_and(|id| !ids.contains(&id)) {
            continue;
        }
        if ids.start() == ids.end() {
            if assigned.contains(ids.start()) {
                let estimate = estimates.entry(*ids.start()).or_default();
                estimate.items += meta.item_count;
                estimate.bytes += meta.file_size + table.referenced_blob_bytes()?;
            }
            continue;
        }
        let mut add = |id: u16, items: u64, blob_bytes: u64| {
            let estimate = estimates.entry(id).or_default();
            estimate.items += items;
            estimate.bytes += proportion(meta.file_size, items, meta.item_count) + blob_bytes;
        };

        let (mut counted, mut counted_blob_bytes) = (0, 0);
        let mut capped = Vec::new();
        for &id in assigned.range(ids) {
            let (mut count, mut blob_bytes) = (0, 0);
            for entry in table.range(id_bounds(id)).take(PROBE_CAP as usize) {
                let entry = entry?;
                if u8::from(entry.key.value_type) == POINTER {
                    blob_bytes += pointed_size(&entry.value).context("A pointer to a blob file doesn't read")?;
                }
                count += 1;
            }
            if count < PROBE_CAP {
                counted += count;
                counted_blob_bytes += blob_bytes;
                add(id, count, blob_bytes);
            } else {
                capped.push((id, blob_bytes));
            }
        }
        let left = meta.item_count.saturating_sub(counted);
        let left_blob_bytes = table.referenced_blob_bytes()?.saturating_sub(counted_blob_bytes);
        let sampled: u64 = capped.iter().map(|(_, blob_bytes)| blob_bytes).sum();
        for (index, &(id, blob_bytes)) in capped.iter().enumerate() {
            let even = |total| even_share(total, capped.len() as u64, index as u64);
            // A space's first values show how large its values run, so the rest of the blob bytes go by those
            let blob_bytes = match sampled {
                0 => even(left_blob_bytes),
                _ => proportion(left_blob_bytes, blob_bytes, sampled),
            };
            add(id, even(left), blob_bytes);
        }
    }
    Ok(estimates)
}

/// The bytes in `keyspace`'s active memtable, which aren't in its tables yet
#[cfg(feature = "overseer")]
pub(crate) fn memtable_size(keyspace: &fjall::Keyspace) -> u64 {
    keyspace.tree.active_memtable().size()
}

/// The size on disk of the value a pointer entry points to. lsm-tree stores the value's offset, its blob file's id and
/// its size on disk, each a LEB128 varint, then its size. Tables are written that way, so it only changes with
/// lsm-tree's on-disk format.
fn pointed_size(pointer: &[u8]) -> Option<u64> {
    let mut bytes = pointer.iter();
    let mut varint = || {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *bytes.next()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    };
    varint()?;
    varint()?;
    varint()
}

/// The id a key starts with. A key too short for one is padded with zeros, which keeps a table's first and last ids
/// around every key it holds.
fn id_of(key: &[u8]) -> u16 {
    u16::from_be_bytes([key.first().copied().unwrap_or(0), key.get(1).copied().unwrap_or(0)])
}

/// Every stored key of the space `id`
fn id_bounds(id: u16) -> (Bound<Slice>, Bound<Slice>) {
    let end = id.checked_add(1).map_or(Bound::Unbounded, |next| Bound::Excluded(Slice::from(next.to_be_bytes())));
    (Bound::Included(Slice::from(id.to_be_bytes())), end)
}

/// `total` × `part` / `whole`, rounded down
fn proportion(total: u64, part: u64, whole: u64) -> u64 {
    if whole == 0 {
        return 0;
    }
    u64::try_from(u128::from(total) * u128::from(part) / u128::from(whole)).unwrap_or(u64::MAX)
}

/// The `index`th of `parts` even shares of `total`, the first ones a unit larger so the shares add up to `total`
fn even_share(total: u64, parts: u64, index: u64) -> u64 {
    total / parts + u64::from(index < total % parts)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use anyhow::Result;
    use fjall::{KeyspaceCreateOptions, OptimisticTxDatabase};

    use super::*;
    use crate::{NoTx, Readable};

    /// Writes `rows` rows of each space into `shared` and flushes them as one table
    fn flush(shared: &OptimisticTxKeyspace, rows: &[(u16, u32)], next: &mut BTreeMap<u16, u32>) -> Result<()> {
        for &(id, count) in rows {
            let start = next.entry(id).or_default();
            for row in *start..*start + count {
                shared.inner().insert([&id.to_be_bytes()[..], &row.to_be_bytes()].concat(), [7; 100])?;
            }
            *start += count;
        }
        shared.inner().rotate_memtable_and_wait()?;
        Ok(())
    }

    fn exact(db: &OptimisticTxDatabase, shared: &OptimisticTxKeyspace, id: u16) -> u64 {
        NoTx.prefix(db, shared, id.to_be_bytes()).count() as u64
    }

    #[test]
    fn shares_match_exact_counts_on_a_seeded_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = OptimisticTxDatabase::builder(dir.path()).open()?;
        // Compacting the tables together would change what each holds
        let leveled = fjall::compaction::Leveled::default().with_l0_threshold(u8::MAX);
        let shared = db.keyspace("shared", || KeyspaceCreateOptions::default().compaction_strategy(Arc::new(leveled)))?;
        let (big, small) = ([3, 9], [1, 4, 5, 6, 10]);
        let mut next = BTreeMap::new();
        // A table of each big space alone, then one with every space and rows under an id no space has
        flush(&shared, &[(3, 2000)], &mut next)?;
        flush(&shared, &[(9, 3000)], &mut next)?;
        flush(&shared, &[(1, 10), (3, 400), (4, 1), (5, 250), (6, 20), (7, 50), (9, 400), (10, 3)], &mut next)?;
        let assigned: BTreeSet<u16> = big.into_iter().chain(small).collect();

        let estimates = estimate_shared(&shared, &assigned, None).expect("the tables read");
        assert!(!estimates.contains_key(&7), "an id no space has gets nothing");
        for id in small {
            assert_eq!(estimates[&id].items, exact(&db, &shared, id), "a small space's count is exact");
        }
        // The shared table's rows past the probed ones go to the big spaces at even shares
        let probed: u64 = small.iter().map(|id| exact(&db, &shared, *id)).sum();
        let left = (10 + 400 + 1 + 250 + 20 + 50 + 400 + 3) - probed;
        assert_eq!(estimates[&3].items, 2000 + left / 2);
        assert_eq!(estimates[&9].items, 3000 + left / 2);
        for id in big {
            let off = estimates[&id].items.abs_diff(exact(&db, &shared, id));
            assert!(off <= 400, "a big space is only off by its share of the shared table");
        }

        let bytes: u64 = estimates.values().map(|estimate| estimate.bytes).sum();
        let on_disk = shared.inner().disk_space();
        // Each share is rounded down, so a few bytes go unattributed
        assert!(bytes <= on_disk && bytes + 16 >= on_disk, "{bytes} of {on_disk} bytes attributed");

        let one = estimate_shared(&shared, &assigned, Some(4)).expect("the tables read");
        assert_eq!(one[&4], estimates[&4], "estimating one space gives its share of the whole");
        assert_eq!(one[&3].items, left / 2, "it skips the tables that can't hold the space");
        Ok(())
    }

    #[test]
    fn shares_split_evenly_and_add_up() {
        assert_eq!((0..3).map(|index| even_share(10, 3, index)).collect::<Vec<_>>(), [4, 3, 3]);
        assert_eq!(proportion(1000, 1, 3), 333);
        assert_eq!(proportion(1000, 0, 0), 0);
        assert_eq!((id_of(&[1]), id_of(&[1, 2, 3])), (256, 258));
    }
}
