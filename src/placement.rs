//! Placement of a space, in the shared keyspace or a dedicated one.

use std::sync::Arc;

use fjall::config::{
    BlockSizePolicy, BloomConstructionPolicy, CompressionPolicy, FilterPolicy, FilterPolicyEntry, PartitioningPolicy,
};
use fjall::{CompressionType, KeyspaceCreateOptions, KvSeparationOptions};

/// Keyspace a space lives in
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Placement {
    /// A prefix in the shared keyspace, which keeps values of [`SHARED_SEPARATION_THRESHOLD`] or more in blob files
    ///
    /// A rewritten or removed large value stays on disk until its blob file is unused or compacted. A space that
    /// rewrites large values often wastes less disk in a dedicated keyspace.
    #[default]
    Shared,
    /// A keyspace of its own, with its own storage options
    Dedicated(Dedicated),
}

impl From<Dedicated> for Placement {
    fn from(dedicated: Dedicated) -> Self {
        Self::Dedicated(dedicated)
    }
}

/// Smallest value the shared keyspace keeps in blob files, the size of a data block
pub const SHARED_SEPARATION_THRESHOLD: u32 = 4 * 1024;

/// Options of a space's dedicated keyspace, which default to fjall's with partitioned filter blocks
///
/// The options are fixed when the keyspace is created. A later change only logs a warning. Moving the space to
/// [`Placement::Shared`] for one release and back applies it, copying the space twice.
#[derive(Clone, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Dedicated {
    memtable_size: u64,
    data_block_size: u32,
    expect_point_read_hits: bool,
    filters: Filters,
    compression: bool,
    manual_journal_persist: bool,
    blob: Option<BlobOptions>,
    fifo_bytes: Option<u64>,
}

/// A keyspace's bloom filters
#[derive(Clone, Copy, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
enum Filters {
    /// fjall's own
    Default,
    BitsPerKey(u8),
    None,
}

impl Dedicated {
    /// Creates options with the given maximum memtable size in bytes.
    pub fn new(memtable_size: u64) -> Self {
        Self {
            memtable_size,
            data_block_size: 4 * 1024,
            expect_point_read_hits: false,
            filters: Filters::Default,
            compression: true,
            manual_journal_persist: false,
            blob: None,
            fifo_bytes: None,
        }
    }

    /// The shared keyspace's settings
    pub(crate) fn shared(memtable_size: u64) -> Self {
        Self::new(memtable_size).blob(BlobOptions::default().separation_threshold(SHARED_SEPARATION_THRESHOLD))
    }

    /// Sets the data block size in bytes. Defaults to 4 KiB.
    pub fn data_block_size(mut self, bytes: u32) -> Self {
        self.data_block_size = bytes;
        self
    }

    /// Sets bloom filters of `bits` per key in every level.
    pub fn bloom_bits_per_key(mut self, bits: u8) -> Self {
        self.filters = Filters::BitsPerKey(bits);
        self
    }

    /// Disables bloom filters, making every point read check every level.
    pub fn no_filters(mut self) -> Self {
        self.filters = Filters::None;
        self
    }

    /// Skips the last level's filters.
    ///
    /// **Enable this only if point reads generally are expected to find a key-value pair.**
    pub fn expect_point_read_hits(mut self) -> Self {
        self.expect_point_read_hits = true;
        self
    }

    /// Disables compression of data blocks and separated values.
    pub fn uncompressed(mut self) -> Self {
        self.compression = false;
        self
    }

    /// Leaves persisting the journal to the caller.
    pub fn manual_journal_persist(mut self) -> Self {
        self.manual_journal_persist = true;
        self
    }

    /// Enables key-value separation.
    pub fn blob(mut self, blob: BlobOptions) -> Self {
        self.blob = Some(blob);
        self
    }

    /// Drops the oldest tables once the keyspace exceeds `bytes`, for append-only data.
    pub fn fifo(mut self, bytes: u64) -> Self {
        self.fifo_bytes = Some(bytes);
        self
    }

    pub(crate) fn has_blob(&self) -> bool {
        self.blob.is_some()
    }

    pub(crate) fn memtable_size(&self) -> u64 {
        self.memtable_size
    }

    /// The settings that differ from a new one's, as Overseer lists them
    #[cfg(feature = "overseer")]
    pub(crate) fn traits(&self) -> Vec<String> {
        use bytesize::ByteSize;

        let new = Self::new(self.memtable_size);
        let mut traits = Vec::new();
        if self.blob.is_some() {
            traits.push("Blobs".to_owned());
        }
        if let Some(bytes) = self.fifo_bytes {
            traits.push(format!("FIFO {}", ByteSize(bytes)));
        }
        if !self.compression {
            traits.push("Uncompressed".to_owned());
        }
        match self.filters {
            Filters::Default => {}
            Filters::BitsPerKey(bits) => traits.push(format!("Bloom {bits} bits/key")),
            Filters::None => traits.push("No filters".to_owned()),
        }
        if self.data_block_size != new.data_block_size {
            traits.push(format!("{} blocks", ByteSize(u64::from(self.data_block_size))));
        }
        if self.expect_point_read_hits {
            traits.push("Point read hits".to_owned());
        }
        if self.manual_journal_persist {
            traits.push("Manual journal persist".to_owned());
        }
        traits
    }

    /// The settings as fjall takes them. Everything left at its default keeps fjall's.
    pub(crate) fn create_options(&self) -> KeyspaceCreateOptions {
        let mut options = KeyspaceCreateOptions::default()
            .max_memtable_size(self.memtable_size)
            .data_block_size_policy(BlockSizePolicy::all(self.data_block_size))
            .manual_journal_persist(self.manual_journal_persist)
            .expect_point_read_hits(self.expect_point_read_hits)
            .filter_block_partitioning_policy(PartitioningPolicy::all(true));

        let filter = match self.filters {
            Filters::Default => None,
            Filters::BitsPerKey(bits) => Some(FilterPolicyEntry::Bloom(BloomConstructionPolicy::BitsPerKey(f32::from(bits)))),
            Filters::None => Some(FilterPolicyEntry::None),
        };
        if let Some(filter) = filter {
            options = options.filter_policy(FilterPolicy::all(filter));
        }

        if !self.compression {
            options = options.data_block_compression_policy(CompressionPolicy::new([CompressionType::None]));
        }

        if let Some(blob) = &self.blob {
            let mut separation = KvSeparationOptions::default()
                .file_target_size(blob.file_target_size)
                .separation_threshold(blob.separation_threshold);
            if !self.compression {
                separation = separation.compression(CompressionType::None);
            }
            options = options.with_kv_separation(Some(separation));
        }

        if let Some(bytes) = self.fifo_bytes {
            options = options.compaction_strategy(Arc::new(fjall::compaction::Fifo::new(bytes, None)));
        }

        options
    }
}

/// Key-value separation options of a dedicated keyspace
#[derive(Clone, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct BlobOptions {
    /// Target size of a blob file in bytes
    pub file_target_size: u64,
    /// Smallest value kept in blob files, in bytes
    pub separation_threshold: u32,
}

impl Default for BlobOptions {
    fn default() -> Self {
        Self {
            file_target_size: 64 * 1024 * 1024,
            separation_threshold: 1024,
        }
    }
}

impl BlobOptions {
    /// Sets the target size of a blob file in bytes. Defaults to 64 MiB.
    pub fn file_target_size(mut self, bytes: u64) -> Self {
        self.file_target_size = bytes;
        self
    }

    /// Sets the smallest value kept in blob files, in bytes. Defaults to 1 KiB.
    pub fn separation_threshold(mut self, threshold: u32) -> Self {
        self.separation_threshold = threshold;
        self
    }
}

#[cfg(test)]
mod tests {
    use fjall::{AbstractTree, Database};

    use super::*;

    const MIB: u64 = 1024 * 1024;

    /// What a keyspace created with `options` stores of them. The memtable size, journal persisting, point read hits
    /// and compaction strategy aren't readable back.
    fn created(db: &Database, name: &str, options: KeyspaceCreateOptions) -> impl std::fmt::Debug + PartialEq + use<> {
        let keyspace = db.keyspace(name, || options).unwrap();
        let config = keyspace.tree.tree_config();
        (
            config.data_block_size_policy.clone(),
            config.data_block_compression_policy.clone(),
            config.filter_policy.clone(),
            config.filter_block_partitioning_policy.clone(),
            config.kv_separation_opts.clone(),
        )
    }

    /// Each case against the options today's `SpaceOptions` built for the same settings, plus the filter partitioning
    /// that's now always on
    #[test]
    fn settings_become_the_create_options_space_options_did() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::builder(dir.path()).open().unwrap();
        let space_options = || KeyspaceCreateOptions::default().filter_block_partitioning_policy(PartitioningPolicy::all(true));
        let cases = [
            (Dedicated::new(2 * MIB), space_options().max_memtable_size(2 * MIB)),
            (
                Dedicated::new(8 * MIB)
                    .data_block_size(16 * 1024)
                    .bloom_bits_per_key(12)
                    .uncompressed()
                    .blob(BlobOptions::default().file_target_size(32 * MIB).separation_threshold(512)),
                space_options()
                    .max_memtable_size(8 * MIB)
                    .data_block_size_policy(BlockSizePolicy::all(16 * 1024))
                    .filter_policy(FilterPolicy::all(FilterPolicyEntry::Bloom(BloomConstructionPolicy::BitsPerKey(12.0))))
                    .data_block_compression_policy(CompressionPolicy::new([CompressionType::None]))
                    .with_kv_separation(Some(
                        KvSeparationOptions::default()
                            .file_target_size(32 * MIB)
                            .separation_threshold(512)
                            .compression(CompressionType::None),
                    )),
            ),
            (
                Dedicated::new(MIB).no_filters().blob(BlobOptions::default()),
                space_options().filter_policy(FilterPolicy::all(FilterPolicyEntry::None)).with_kv_separation(Some(
                    KvSeparationOptions::default().file_target_size(64 * MIB).separation_threshold(1024),
                )),
            ),
        ];
        for (index, (dedicated, expected)) in cases.into_iter().enumerate() {
            let got = created(&db, &format!("got{index}"), dedicated.create_options());
            assert_eq!(got, created(&db, &format!("expected{index}"), expected), "case {index}");
        }
    }
}
