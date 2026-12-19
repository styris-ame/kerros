//! Spaces of large blobs, written and read in chunks.

use std::marker::PhantomData;
use std::mem::DropGuard;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, anyhow, bail};
use derive_where::derive_where;
use fjall::{Conflict, OptimisticTxDatabase, OptimisticWriteTx, OwnedWriteBatch, Slice};
use log::{error, warn};
use migrateable::HashedTypeDef;

use crate::database::{Gate, GateEntry, SpaceGroup, StageSpace, Work};
use crate::key_slice::ToKeySlice;
use crate::placement::{Dedicated, Placement};
use crate::space::RawSpace;
use crate::space_type::{Declared, SpaceKind, SpaceType};
use crate::{AsReadable, FjallResult, KeySource, NoTx, OverseerKey, Readable};

/// A manifest's blob id, total length and chunk size
const MANIFEST_LEN: usize = 16 + 8 + 4;

static NEXT_SPACE_ID: AtomicU64 = AtomicU64::new(0);

/// A new id for each opening of a space, which is never reused the way an address can be
pub(crate) fn next_space_id() -> u64 {
    NEXT_SPACE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Size of every chunk of a blob but the last, chosen per blob
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkSize(u32);

impl ChunkSize {
    /// Smallest chunk size, 64 KiB
    pub const MIN: Self = Self(64 * 1024);
    /// Largest chunk size, 8 MiB, held in memory per chunk written or read
    pub const MAX: Self = Self(8 * 1024 * 1024);

    /// Creates a chunk size, or returns `None` outside [`MIN`](Self::MIN) and [`MAX`](Self::MAX).
    #[must_use]
    pub const fn new(bytes: u32) -> Option<Self> {
        if bytes >= Self::MIN.0 && bytes <= Self::MAX.0 {
            Some(Self(bytes))
        } else {
            None
        }
    }

    /// Returns the size in bytes.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Locator for a blob's chunk run: chunks live under `blob_id ++ index` keys,
/// independent of the user key, so a blob can be staged before its key is known
/// (e.g. while a content hash is still being computed from the stream). Its
/// chunk size is whatever the blob was written with, never checked against
/// [`ChunkSize`]'s bounds, so every stored blob stays readable.
#[derive(Clone, Copy)]
pub(crate) struct BlobManifest {
    pub(crate) blob_id: [u8; 16],
    pub(crate) total_len: u64,
    pub(crate) chunk_size: u32,
}

impl BlobManifest {
    pub(crate) fn chunk_count(&self) -> u32 {
        if self.chunk_size == 0 {
            return 0;
        }
        #[expect(clippy::cast_possible_truncation, reason = "chunk count fits u32 for any u64 length with chunk_size >= 1KiB")]
        {
            self.total_len.div_ceil(u64::from(self.chunk_size)) as u32
        }
    }

    fn encode(&self) -> [u8; MANIFEST_LEN] {
        let mut buffer = [0u8; MANIFEST_LEN];
        buffer[..16].copy_from_slice(&self.blob_id);
        buffer[16..24].copy_from_slice(&self.total_len.to_be_bytes());
        buffer[24..].copy_from_slice(&self.chunk_size.to_be_bytes());
        buffer
    }

    pub(crate) fn decode(raw: &[u8]) -> Result<Self> {
        let invalid = || anyhow!("Invalid large blob manifest of {} bytes", raw.len());
        let (blob_id, rest) = raw.split_first_chunk::<16>().ok_or_else(invalid)?;
        let (total_len, chunk_size) = rest.split_first_chunk::<8>().ok_or_else(invalid)?;
        let chunk_size: [u8; 4] = chunk_size.try_into().map_err(|_| invalid())?;
        Ok(Self {
            blob_id: *blob_id,
            total_len: u64::from_be_bytes(*total_len),
            chunk_size: u32::from_be_bytes(chunk_size),
        })
    }
}

fn chunk_key(blob_id: &[u8; 16], index: u32) -> [u8; 20] {
    let mut key = [0u8; 20];
    key[..16].copy_from_slice(blob_id);
    key[16..].copy_from_slice(&index.to_be_bytes());
    key
}

/// The parts a staged blob needs for cleanup, shared by the writer, [`StagedBlob`]
/// and the space itself. One is created per opened space, and `id` identifies that
/// opening.
struct BlobStorage {
    id: u64,
    chunks: RawSpace,
    staging: RawSpace,
    database: OptimisticTxDatabase,
    gate: Arc<Gate>,
}

impl BlobStorage {
    /// Writes `chunk` at its index in one batch, along with the staging marker if `marker` is set.
    /// Call it inside [`Gate::write`].
    fn write_staged(&self, blob_id: &[u8; 16], marker: bool, chunk: Option<(u32, &[u8])>) -> Result<()> {
        let mut batch = OwnedWriteBatch::with_capacity(self.database.inner().clone(), 2);
        if marker {
            batch.insert(self.staging.keyspace().inner(), self.staging.stored(blob_id), []);
        }
        if let Some((index, chunk)) = chunk {
            batch.insert(self.chunks.keyspace().inner(), self.chunks.stored(&chunk_key(blob_id, index)), chunk);
        }
        Ok(batch.commit()?)
    }

    /// Errors unless `blob_id` still has its staging marker. Partial blobs check it before every
    /// read and write, but never write it again, since a marker put back after a commit would get
    /// a saved blob swept on the next open.
    fn ensure_marked(&self, blob_id: &[u8; 16]) -> Result<()> {
        if !self.staging.contains(&NoTx, blob_id)? {
            return Err(anyhow!("Partial blob's staging marker is missing"));
        }
        Ok(())
    }

    /// Deletes every staged chunk of `blob_id` plus its staging marker. Scans by
    /// prefix rather than trusting a count so it also covers partial writes.
    fn discard_staged(&self, blob_id: &[u8; 16]) -> Result<usize> {
        let mut batch = OwnedWriteBatch::with_capacity(self.database.inner().clone(), 8);
        let mut removed = 0;
        for guard in self.chunks.scan(&self.database.read_tx(), blob_id) {
            batch.remove(self.chunks.keyspace().inner(), guard.key()?);
            removed += 1;
        }
        batch.remove(self.staging.keyspace().inner(), self.staging.stored(blob_id));
        batch.commit()?;
        Ok(removed)
    }
}

/// Space of `K` keys and blobs of any size, stored in chunks
///
/// A blob is staged outside any transaction, then made visible by [`commit`](Self::commit) in one. A staged blob that
/// is never committed is deleted on drop, or on the next open after a crash.
#[derive_where(Clone)]
pub struct LargeBlobSpace<K> {
    manifests: RawSpace,
    storage: Arc<BlobStorage>,
    _marker: PhantomData<fn() -> K>,
}

#[cfg(feature = "overseer")]
impl<K> crate::overseer::SpaceHandle for LargeBlobSpace<K> {
    fn primary_part(&self) -> &RawSpace {
        &self.manifests
    }
}

impl<K: HashedTypeDef> SpaceType for LargeBlobSpace<K> {
    const KIND: SpaceKind = SpaceKind::LargeBlob;
    const TYPE_HASHES: &'static [u128] = &[K::TYPE_HASH];
}

impl<K: KeySource<K> + HashedTypeDef + OverseerKey> StageSpace for LargeBlobSpace<K> {
    type Options = Dedicated;

    /// Opens the three parts (`{name}.manifests`, `{name}.chunks`, `{name}.staging`), and sweeps the chunks an
    /// interrupted upload left behind.
    ///
    /// The chunks get a keyspace of their own, created with `chunks`, which needs
    /// key-value separation, since chunks are the large payloads. Every blob shares
    /// it, whatever its chunk size, so its memtable and file sizes should suit the
    /// largest chunks written to this space. Manifests and staging markers are small
    /// and shared.
    fn stage(group: &mut SpaceGroup, name: &str, chunks: Dedicated) -> Result<Self> {
        let full_name = group.claim(name)?;
        let space = Self::stage_parts(group, &full_name, chunks, &Declared::of::<Self>())?;
        #[cfg(feature = "overseer")]
        group.register(name, crate::overseer::Registration::blob(&space))?;
        Ok(space)
    }
}

#[cfg(feature = "overseer")]
impl<K> LargeBlobSpace<K> {
    /// The manifests, chunks and staging parts, in that order.
    pub(crate) fn parts(&self) -> [&RawSpace; 3] {
        [&self.manifests, &self.storage.chunks, &self.storage.staging]
    }

    /// The part holding each blob's manifest, under its key.
    pub(crate) fn manifests(&self) -> &RawSpace {
        &self.manifests
    }
}

impl<K: KeySource<K>> LargeBlobSpace<K> {
    /// Stages the parts `{full_name}.manifests`, `.chunks` and `.staging`, each `declared` as the space it's part of,
    /// without telling Overseer. A [`HeldBlobSpace`](crate::HeldBlobSpace)'s variants are staged this way under its
    /// own name, and Overseer shows them as part of it.
    pub(crate) fn stage_parts(group: &mut SpaceGroup, full_name: &str, chunks: Dedicated, declared: &Declared) -> Result<Self>
    where
        K: 'static,
    {
        if !chunks.has_blob() {
            bail!(
                "The chunks of `{full_name}` need key-value separation, or every compaction of their keyspace rewrites \
                 them. Give their `Dedicated` a `.blob(BlobOptions::default())`."
            );
        }

        let manifests = group.open_space(&format!("{full_name}.manifests"), Placement::Shared, declared)?;
        let chunks = group.open_space(&format!("{full_name}.chunks"), chunks.into(), declared)?;
        let staging = group.open_space(&format!("{full_name}.staging"), Placement::Shared, declared)?;
        let space = Self {
            manifests,
            storage: Arc::new(BlobStorage {
                id: next_space_id(),
                chunks,
                staging,
                database: group.database().clone(),
                gate: group.gate().clone(),
            }),
            _marker: PhantomData,
        };
        let (sweeper, full_name) = (space.clone(), full_name.to_owned());
        group.when_open(move || sweeper.cleanup_orphans(&full_name));
        Ok(space)
    }

    /// Deletes chunk runs whose staging marker outlived its writer or partial blob:
    /// a crash, a closed database or a dropped partial blob leaves the marker
    /// behind, and this runs before this opening has staged anything, so every
    /// marker found here is garbage. Partial blobs from earlier openings can't be
    /// used with this one, so none of them can add to a run swept here.
    fn cleanup_orphans(&self, space_name: &str) -> Result<()> {
        let staging = &self.storage.staging;
        let orphans: Vec<[u8; 16]> = staging
            .scan(&self.storage.database.read_tx(), &[])
            .map(|guard| {
                let key = guard.key()?;
                let marker = staging.body(&key);
                marker.try_into().map_err(|_| anyhow!("Invalid staging marker key of {} bytes", marker.len()))
            })
            .collect::<Result<_>>()?;

        for blob_id in orphans {
            let removed = self.storage.discard_staged(&blob_id)?;
            warn!("Removed {removed} orphaned large blob chunks in '{space_name}' left by an interrupted upload");
        }

        Ok(())
    }

    /// The manifest stored under `manifest_key`, a key's encoding.
    fn read_manifest(&self, tx: &impl Readable, manifest_key: &[u8]) -> Result<Option<BlobManifest>> {
        match self.manifests.get(tx, manifest_key)? {
            Some(raw) => Ok(Some(BlobManifest::decode(&raw)?)),
            None => Ok(None),
        }
    }

    fn get_manifest(&self, tx: &impl Readable, key: impl ToKeySlice<K>) -> Result<Option<BlobManifest>> {
        self.read_manifest(tx, &key.to_slice())
    }

    /// Starts staging a blob in chunks of `chunk_size`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the database is closed.
    pub fn writer(&self, chunk_size: ChunkSize) -> Result<LargeBlobWriter> {
        Ok(LargeBlobWriter {
            run: StagedRun::enter(&self.storage, uuid::Uuid::now_v7().into_bytes())?,
            buffer: Vec::new(),
            chunk_size,
            next_index: 0,
            total_len: 0,
            poisoned: false,
        })
    }

    /// Stages `bytes` as a blob in chunks of `chunk_size`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the database is closed.
    pub fn stage(&self, bytes: &[u8], chunk_size: ChunkSize) -> Result<StagedBlob> {
        let mut writer = self.writer(chunk_size)?;
        writer.write(bytes)?;
        writer.finalize()
    }

    /// Starts staging a blob in chunks of `chunk_size`, one chunk per call over any number of calls.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the database is closed.
    pub fn start_partial(&self, chunk_size: ChunkSize) -> Result<PartialBlob> {
        let blob_id = uuid::Uuid::now_v7().into_bytes();
        self.storage.gate.write(|| self.storage.write_staged(&blob_id, true, None))??;
        Ok(PartialBlob {
            space_id: self.storage.id,
            blob_id,
            chunk_size,
            chunk_count: 0,
            total_len: 0,
            unsettled: false,
        })
    }

    /// Whether `partial` was started by this opening of this space.
    pub(crate) fn owns(&self, partial: &PartialBlob) -> bool {
        partial.space_id == self.storage.id
    }

    /// Appends `chunk`, which must be full unless it is the last, returning `false` if `partial` belongs to another
    /// space or open.
    ///
    /// A failed append may be retried without adding the chunk twice.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if `chunk` is empty, oversized or follows a short chunk, if the blob is
    /// full or was discarded, or if the database is closed.
    pub fn append_partial(&self, partial: &mut PartialBlob, chunk: &[u8]) -> Result<bool> {
        if !self.owns(partial) {
            return Ok(false);
        }
        let chunk_size = u64::from(partial.chunk_size.get());
        let len = chunk.len() as u64;
        if chunk.is_empty() || len > chunk_size {
            return Err(anyhow!("A partial blob chunk must be 1 to {chunk_size} bytes, not {len}"));
        }
        if partial.total_len != u64::from(partial.chunk_count) * chunk_size {
            return Err(anyhow!("Nothing can be added to a partial blob after a short chunk"));
        }
        let (Some(chunk_count), Some(total_len)) = (partial.chunk_count.checked_add(1), partial.total_len.checked_add(len))
        else {
            return Err(anyhow!("Partial blob is too large to add to"));
        };

        // Only cleared once the chunk is known to be written, since a failure can still have written it
        partial.unsettled = true;
        let storage = &self.storage;
        storage.gate.write(|| -> Result<()> {
            storage.ensure_marked(&partial.blob_id)?;
            storage.write_staged(&partial.blob_id, false, Some((partial.chunk_count, chunk)))
        })??;

        partial.chunk_count = chunk_count;
        partial.total_len = total_len;
        partial.unsettled = false;
        Ok(true)
    }

    /// Reads every chunk appended so far into one buffer, returning `None` if `partial` belongs to another space or
    /// open.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the blob was discarded, or if the database is closed.
    pub fn read_partial(&self, partial: &PartialBlob) -> Result<Option<Vec<u8>>> {
        if !self.owns(partial) {
            return Ok(None);
        }
        self.storage.gate.ensure_open()?;
        self.storage.ensure_marked(&partial.blob_id)?;
        let reader = LargeBlobReader {
            chunks: self.storage.chunks.clone(),
            manifest: BlobManifest {
                blob_id: partial.blob_id,
                total_len: partial.total_len,
                chunk_size: partial.chunk_size.get(),
            },
            next_index: 0,
        };
        reader.read_all(&NoTx).map(Some)
    }

    /// Finishes `partial` into a [`StagedBlob`], returning `None` if it belongs to another space or open.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the blob was discarded, or if the database is closed. The blob is
    /// then discarded.
    pub fn finish_partial(&self, partial: PartialBlob) -> Result<Option<StagedBlob>> {
        if !self.owns(&partial) {
            return Ok(None);
        }
        // Counted on the gate before the marker is checked, so a close either waits for it or stops it
        let run = StagedRun::enter(&self.storage, partial.blob_id)?;
        let storage = &self.storage;
        storage.gate.write(|| -> Result<()> {
            storage.ensure_marked(&partial.blob_id)?;
            if partial.unsettled {
                let mut batch = OwnedWriteBatch::with_capacity(storage.database.inner().clone(), 1);
                let chunk = storage.chunks.stored(&chunk_key(&partial.blob_id, partial.chunk_count));
                batch.remove(storage.chunks.keyspace().inner(), chunk);
                batch.commit()?;
            }
            Ok(())
        })??;

        Ok(Some(StagedBlob::new(run, partial.total_len, partial.chunk_size, partial.chunk_count)))
    }

    /// Deletes `partial`'s chunks, unless it belongs to another space or open.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the blob was already discarded, or if the database is closed.
    pub fn discard_partial(&self, partial: PartialBlob) -> Result<()> {
        if !self.owns(&partial) {
            return Ok(());
        }
        let storage = &self.storage;
        storage.gate.write(|| -> Result<()> {
            storage.ensure_marked(&partial.blob_id)?;
            storage.discard_staged(&partial.blob_id)?;
            Ok(())
        })?
    }

    /// Commits `staged` under `key` in `tx`, returning `false` and writing nothing if `key` already holds a blob.
    ///
    /// `staged` must be staged before `tx` begins. `tx` keeps it alive until it commits or drops, and a conflicting
    /// commit can be retried in a new transaction.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if `staged` was committed, discarded, staged after `tx` began or by
    /// another space, if `key` can't be stored, or if the database is closed.
    pub fn commit(&self, tx: &mut impl BlobTx, key: impl ToKeySlice<K>, staged: &StagedBlob) -> Result<bool> {
        let run = &staged.0.run;
        // A blob staged in one space (or one database instance, e.g. before a
        // backup restore swapped it out) must not produce a manifest in another:
        // the manifest would point at chunks this space does not hold.
        if !self.staged_here(staged) {
            return Err(anyhow!("Staged blob belongs to a different space or database instance"));
        }
        self.storage.gate.ensure_open()?;

        // Reading the marker inside the transaction also puts it in the conflict
        // set, so two transactions committing the same blob can't both land.
        if !self.storage.staging.contains(&**tx, &run.blob_id)? {
            // Staging writes outside every transaction, so one begun before the blob was staged can't see it
            if self.storage.staging.contains(&NoTx, &run.blob_id)? {
                return Err(anyhow!(
                    "The blob was staged after this transaction began, so the transaction can't see it. Stage blobs \
                     before beginning the transaction that commits them."
                ));
            }
            return Err(anyhow!("Staged blob was already committed or discarded"));
        }

        let manifest_key = key.to_slice();
        if self.manifests.contains(&**tx, &manifest_key)? {
            return Ok(false);
        }

        let manifest = BlobManifest {
            blob_id: run.blob_id,
            total_len: staged.0.total_len,
            chunk_size: staged.0.chunk_size.get(),
        };
        self.manifests.insert(tx, &manifest_key, manifest.encode())?;
        self.storage.staging.remove(tx, &run.blob_id);
        tx.keep_staged(staged.clone());
        Ok(true)
    }

    /// Whether `staged` was written by this opening of this space.
    pub(crate) fn staged_here(&self, staged: &StagedBlob) -> bool {
        self.storage.id == staged.0.run.storage.id
    }

    /// Removes the blob under `key`, returning `true` if it existed.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the manifest doesn't decode.
    pub fn remove(&self, tx: &mut OptimisticWriteTx, key: impl ToKeySlice<K>) -> Result<bool> {
        self.remove_at(tx, &key.to_slice())
    }

    /// [`remove`](Self::remove) for a key's encoding.
    pub(crate) fn remove_at(&self, tx: &mut OptimisticWriteTx, manifest_key: &[u8]) -> Result<bool> {
        let Some(raw) = self.manifests.get(&*tx, manifest_key)? else {
            return Ok(false);
        };
        let manifest = BlobManifest::decode(&raw)?;

        for index in 0..manifest.chunk_count() {
            self.storage.chunks.remove(tx, &chunk_key(&manifest.blob_id, index));
        }
        self.manifests.remove(tx, manifest_key);
        Ok(true)
    }

    /// Returns `true` if the space contains a blob under `key`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn contains_key(&self, tx: &impl Readable, key: impl ToKeySlice<K>) -> Result<bool> {
        Ok(self.manifests.contains(tx, &key.to_slice())?)
    }

    /// Returns the size in bytes of the blob under `key`, if it exists.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the manifest doesn't decode.
    pub fn size_of(&self, tx: &impl Readable, key: impl ToKeySlice<K>) -> Result<Option<u64>> {
        Ok(self.get_manifest(tx, key)?.map(|m| m.total_len))
    }

    /// Opens a reader over the blob under `key`, if it exists.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the manifest doesn't decode.
    pub fn reader(&self, tx: &impl Readable, key: impl ToKeySlice<K>) -> Result<Option<LargeBlobReader>> {
        self.reader_at(tx, &key.to_slice())
    }

    /// [`reader`](Self::reader) for a key's encoding.
    pub(crate) fn reader_at(&self, tx: &impl Readable, manifest_key: &[u8]) -> Result<Option<LargeBlobReader>> {
        Ok(self.read_manifest(tx, manifest_key)?.map(|manifest| LargeBlobReader {
            chunks: self.storage.chunks.clone(),
            manifest,
            next_index: 0,
        }))
    }

    /// Reads the blob under `key` into one buffer through `tx`, if it exists.
    ///
    /// Holds the whole blob in memory. Large blobs should stream through [`reader`](Self::reader).
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the manifest doesn't decode, or if a chunk is missing or the wrong
    /// size.
    pub fn read_all(&self, tx: &impl Readable, key: impl ToKeySlice<K>) -> Result<Option<Vec<u8>>> {
        self.reader(tx, key)?.map(|reader| reader.read_all(tx)).transpose()
    }
}

/// Write transaction that keeps the blobs it commits staged until it commits or drops
///
/// Implementors must keep every blob passed to [`keep_staged`](Self::keep_staged) until the inner transaction has
/// committed or been dropped.
pub trait BlobTx: DerefMut<Target = OptimisticWriteTx> {
    /// Keeps `blob` staged until the transaction commits or drops.
    fn keep_staged(&mut self, blob: StagedBlob);
}

/// Write transaction with the staged blobs it keeps
///
/// The transaction must not be swapped out through `DerefMut`.
#[must_use]
pub struct BlobWriteTx {
    tx: OptimisticWriteTx,
    staged: Vec<StagedBlob>,
}

impl BlobWriteTx {
    /// Wraps `tx`.
    pub fn new(tx: OptimisticWriteTx) -> Self {
        Self {
            tx,
            staged: Vec::new(),
        }
    }

    /// Commits the transaction, then releases the staged blobs it kept.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn commit(self) -> FjallResult<Result<(), Conflict>> {
        let Self {
            tx,
            staged,
        } = self;
        let result = tx.commit();
        drop(staged);
        result
    }
}

impl AsReadable for BlobWriteTx {
    type Inner = OptimisticWriteTx;

    fn readable(&self) -> &OptimisticWriteTx {
        &self.tx
    }
}

impl Deref for BlobWriteTx {
    type Target = OptimisticWriteTx;

    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}

impl DerefMut for BlobWriteTx {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tx
    }
}

impl BlobTx for BlobWriteTx {
    fn keep_staged(&mut self, blob: StagedBlob) {
        self.staged.push(blob);
    }
}

/// One upload's chunk run, owned by its writer, or by a finished [`PartialBlob`],
/// and then by its [`StagedBlob`]. Counts as live on the database's closing gate
/// until dropped.
struct StagedRun {
    storage: Arc<BlobStorage>,
    blob_id: [u8; 16],
    _entry: GateEntry,
}

/// A [`StagedRun`] that discards itself when dropped, unless dismissed into a [`StagedBlob`].
type RunGuard = DropGuard<StagedRun, fn(StagedRun)>;

impl StagedRun {
    /// Counts the run as live on the gate, which fails once the database is closed.
    fn enter(storage: &Arc<BlobStorage>, blob_id: [u8; 16]) -> Result<RunGuard> {
        let run = Self {
            storage: storage.clone(),
            blob_id,
            _entry: storage.gate.enter(Work::BlobUpload)?,
        };
        Ok(RunGuard::new(run, |run| run.discard_uncommitted()))
    }

    /// Deletes the run's chunks and marker if the marker is still on disk, which
    /// means no transaction committed it. Does nothing once the database is
    /// closed. Either way, a run left behind is swept by the next open.
    fn discard_uncommitted(&self) {
        let storage = &self.storage;
        let discarded = storage.gate.write(|| -> Result<()> {
            if storage.staging.contains(&NoTx, &self.blob_id)? {
                storage.discard_staged(&self.blob_id)?;
            }
            Ok(())
        });
        if let Ok(Err(e)) = discarded {
            error!("Failed to discard uncommitted large blob: {e:?}");
        }
    }
}

/// Writer of a blob into staged chunks, holding at most one chunk in memory
///
/// Dropping the writer before [`finalize`](Self::finalize) deletes what it wrote. After an error every call fails.
pub struct LargeBlobWriter {
    run: RunGuard,
    buffer: Vec<u8>,
    chunk_size: ChunkSize,
    next_index: u32,
    total_len: u64,
    poisoned: bool,
}

impl LargeBlobWriter {
    fn ensure_usable(&self) -> Result<()> {
        if self.poisoned {
            return Err(anyhow!("Large blob writer is unusable after an earlier error"));
        }
        self.run.storage.gate.ensure_open()
    }

    /// Writes `bytes`, staging every full chunk.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, after an earlier error, or if the database is closed.
    pub fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        self.ensure_usable()?;
        // Only cleared once everything below succeeded.
        self.poisoned = true;
        let len = bytes.len() as u64;
        let chunk_size = self.chunk_size.get() as usize;

        while !bytes.is_empty() {
            if self.buffer.is_empty() && bytes.len() >= chunk_size {
                let (chunk, rest) = bytes.split_at(chunk_size);
                self.commit_chunk(Some(chunk))?;
                bytes = rest;
                continue;
            }

            let take = (chunk_size - self.buffer.len()).min(bytes.len());
            let (part, rest) = bytes.split_at(take);
            self.buffer.extend_from_slice(part);
            bytes = rest;

            if self.buffer.len() == chunk_size {
                let chunk = std::mem::take(&mut self.buffer);
                self.commit_chunk(Some(&chunk))?;
                self.buffer = chunk;
                self.buffer.clear();
            }
        }

        self.total_len += len;
        self.poisoned = false;
        Ok(())
    }

    /// Writes `chunk` as the next chunk, or only the staging marker if `chunk` is
    /// `None`. The marker rides in the same atomic batch as the first write, so no
    /// chunk can ever hit disk without a marker pointing the cleanup at it.
    fn commit_chunk(&mut self, chunk: Option<&[u8]>) -> Result<()> {
        let run = &*self.run;
        let chunk = chunk.map(|chunk| (self.next_index, chunk));
        run.storage.gate.write(|| run.storage.write_staged(&run.blob_id, self.next_index == 0, chunk))??;

        if chunk.is_some() {
            self.next_index += 1;
        }
        Ok(())
    }

    /// Returns the number of bytes written.
    pub fn total_len(&self) -> u64 {
        self.total_len
    }

    /// Stages the last chunk and returns the [`StagedBlob`].
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, after an earlier error, or if the database is closed.
    pub fn finalize(mut self) -> Result<StagedBlob> {
        self.ensure_usable()?;
        if !self.buffer.is_empty() {
            let chunk = std::mem::take(&mut self.buffer);
            self.commit_chunk(Some(&chunk))?;
        } else if self.next_index == 0 {
            self.commit_chunk(None)?;
        }

        Ok(StagedBlob::new(self.run, self.total_len, self.chunk_size, self.next_index))
    }
}

/// Blob staged one chunk per call, holding no handle to the database
///
/// Works only with the space and open that started it. Dropping it keeps its chunks until
/// [`LargeBlobSpace::discard_partial`] or the next open deletes them.
#[must_use]
pub struct PartialBlob {
    /// The one opening of the one space it belongs to
    space_id: u64,
    blob_id: [u8; 16],
    chunk_size: ChunkSize,
    chunk_count: u32,
    total_len: u64,
    /// Set while a chunk is being added, and left set if that fails, since the chunk may have been written anyway
    unsettled: bool,
}

impl PartialBlob {
    /// Returns the number of bytes appended.
    #[must_use]
    pub fn total_len(&self) -> u64 {
        self.total_len
    }
}

/// Blob staged for [`LargeBlobSpace::commit`]
///
/// Clones share the blob. Its chunks are deleted with the last clone unless a transaction committed it.
#[must_use]
#[derive(Clone)]
pub struct StagedBlob(Arc<StagedInner>);

struct StagedInner {
    run: StagedRun,
    total_len: u64,
    chunk_size: ChunkSize,
    chunk_count: u32,
}

impl StagedBlob {
    /// Takes over cleaning up `run`'s chunks, which go when the last clone drops unless committed.
    fn new(run: RunGuard, total_len: u64, chunk_size: ChunkSize, chunk_count: u32) -> Self {
        Self(Arc::new(StagedInner {
            run: RunGuard::dismiss(run),
            total_len,
            chunk_size,
            chunk_count,
        }))
    }

    /// Returns the size of the blob in bytes.
    pub fn total_len(&self) -> u64 {
        self.0.total_len
    }

    /// Returns the number of chunks.
    pub fn chunk_count(&self) -> u32 {
        self.0.chunk_count
    }
}

impl Drop for StagedInner {
    fn drop(&mut self) {
        self.run.discard_uncommitted();
    }
}

/// Reader of a committed blob, one chunk per call, holding no snapshot
///
/// A chunk read after the blob is removed fails.
pub struct LargeBlobReader {
    chunks: RawSpace,
    manifest: BlobManifest,
    next_index: u32,
}

impl LargeBlobReader {
    /// Returns the size of the blob in bytes.
    pub fn total_len(&self) -> u64 {
        self.manifest.total_len
    }

    /// Returns the number of chunks.
    pub fn chunk_count(&self) -> u32 {
        self.manifest.chunk_count()
    }

    /// Returns the blob's id, which changes whenever the blob does.
    pub fn blob_id(&self) -> [u8; 16] {
        self.manifest.blob_id
    }

    /// Moves to the chunk holding `offset`, returning the offset within that chunk.
    pub fn seek(&mut self, offset: u64) -> usize {
        if offset >= self.manifest.total_len {
            self.next_index = self.manifest.chunk_count();
            return 0;
        }
        let chunk_size = u64::from(self.manifest.chunk_size).max(1);
        self.next_index = u32::try_from(offset / chunk_size).unwrap_or(u32::MAX);
        #[expect(clippy::cast_possible_truncation, reason = "the remainder is below a u32 chunk size")]
        {
            (offset % chunk_size) as usize
        }
    }

    /// Reads the next chunk, or returns `None` at the end.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the chunk is missing or the wrong size.
    pub fn next_chunk(&mut self) -> Result<Option<Slice>> {
        if self.next_index >= self.manifest.chunk_count() {
            return Ok(None);
        }

        let chunk = self.chunk(&NoTx, self.next_index)?;
        self.next_index += 1;
        Ok(Some(chunk))
    }

    /// The chunk `index`, read through `tx`
    fn chunk(&self, tx: &impl Readable, index: u32) -> Result<Slice> {
        let Some(chunk) = self.chunks.get(tx, &chunk_key(&self.manifest.blob_id, index))? else {
            return Err(anyhow!("Large blob chunk {index} disappeared mid-read (blob removed concurrently?)"));
        };

        // Every chunk is exactly chunk_size except the final one; anything else
        // means the manifest and chunk run disagree, so fail before serving it.
        let read_so_far = u64::from(index) * u64::from(self.manifest.chunk_size);
        let expected = (self.manifest.total_len - read_so_far).min(u64::from(self.manifest.chunk_size));
        if chunk.len() as u64 != expected {
            return Err(anyhow!("Large blob chunk {index} is {} bytes, expected {expected}", chunk.len()));
        }
        Ok(chunk)
    }

    /// Every remaining chunk read through `tx` and joined into one buffer, for blobs known to be small. Read through
    /// the transaction or snapshot the manifest came from, a blob it holds always reads whole, however long ago it was
    /// taken.
    fn read_all(self, tx: &impl Readable) -> Result<Vec<u8>> {
        #[expect(clippy::cast_possible_truncation, reason = "caller asserts the blob fits in memory")]
        let mut bytes = Vec::with_capacity(self.total_len() as usize);
        for index in self.next_index..self.manifest.chunk_count() {
            bytes.extend_from_slice(&self.chunk(tx, index)?);
        }
        Ok(bytes)
    }
}

impl Iterator for LargeBlobReader {
    type Item = Result<Slice>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_chunk().transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::open_test;
    use crate::{BlobOptions, Database, DatabaseConfig, NoTx};

    type TestSpace = LargeBlobSpace<[u8; 16]>;

    const CHUNK: ChunkSize = ChunkSize(8);

    fn chunks() -> Dedicated {
        Dedicated::new(2 * 1024 * 1024).blob(BlobOptions::default())
    }

    fn open_space(path: &std::path::Path) -> Result<Database<TestSpace>> {
        open_test(DatabaseConfig::new(path), |group| <TestSpace as StageSpace>::stage(group, "blobs", chunks()))
    }

    #[test]
    fn chunks_without_kv_separation_are_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let opened = open_test(DatabaseConfig::new(dir.path()), |group| {
            <TestSpace as StageSpace>::stage(group, "blobs", Dedicated::new(1024 * 1024))
        });
        let error = opened.err().expect("staging fails").to_string();
        assert!(error.starts_with("The chunks of `test/blobs` need key-value separation"), "{error}");
        Ok(())
    }

    fn payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn commit_staged(db: &Database<TestSpace>, key: [u8; 16], staged: &StagedBlob) -> Result<bool> {
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        let inserted = db.commit(&mut tx, key, staged)?;
        tx.commit()??;
        Ok(inserted)
    }

    fn chunk_entry_count(db: &Database<TestSpace>) -> usize {
        db.storage.chunks.scan(&db.read_tx(), &[]).count()
    }

    fn staging_entry_count(db: &Database<TestSpace>) -> usize {
        db.storage.staging.scan(&db.read_tx(), &[]).count()
    }

    #[test]
    fn large_blob_round_trip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_space(dir.path())?;
        let space = &*db;

        // 3 full chunks + a 4-byte tail
        let data = payload(28);
        let staged = space.stage(&data, CHUNK)?;
        assert_eq!(4, staged.chunk_count());
        assert!(commit_staged(&db, [1; 16], &staged)?);
        drop(staged);

        assert!(space.contains_key(&NoTx, [1; 16])?);
        assert_eq!(Some(28), space.size_of(&NoTx, [1; 16])?);

        let reader = space.reader(&NoTx, [1; 16])?.expect("blob should exist");
        assert_eq!(28, reader.total_len());
        let mut streamed = Vec::new();
        for chunk in reader {
            let chunk = chunk?;
            assert!(chunk.len() <= CHUNK.get() as usize);
            streamed.extend_from_slice(&chunk);
        }
        assert_eq!(data, streamed);

        assert_eq!(Some(data), space.read_all(&NoTx, [1; 16])?);
        assert_eq!(0, staging_entry_count(&db));
        Ok(())
    }

    #[test]
    fn large_blob_empty() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_space(dir.path())?;
        let space = &*db;

        let staged = space.stage(&[], CHUNK)?;
        assert_eq!(0, staged.chunk_count());
        assert!(commit_staged(&db, [2; 16], &staged)?);
        drop(staged);

        assert_eq!(Some(0), space.size_of(&NoTx, [2; 16])?);
        assert_eq!(Some(Vec::new()), space.read_all(&NoTx, [2; 16])?);
        Ok(())
    }

    #[test]
    fn large_blob_duplicate_commit_discards_staged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_space(dir.path())?;
        let space = &*db;

        let staged = space.stage(&payload(20), CHUNK)?;
        assert!(commit_staged(&db, [3; 16], &staged)?);
        drop(staged);
        assert_eq!(3, chunk_entry_count(&db));

        // Same key again: commit refuses, dropping the duplicate removes its chunks.
        let duplicate = space.stage(&payload(20), CHUNK)?;
        assert!(!commit_staged(&db, [3; 16], &duplicate)?);
        drop(duplicate);

        assert_eq!(3, chunk_entry_count(&db));
        assert_eq!(0, staging_entry_count(&db));
        assert_eq!(Some(payload(20)), space.read_all(&NoTx, [3; 16])?);
        Ok(())
    }

    #[test]
    fn large_blob_writer_drop_discards() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_space(dir.path())?;
        let space = &*db;

        let mut writer = space.writer(CHUNK)?;
        writer.write(&payload(20))?;
        drop(writer);

        assert_eq!(0, chunk_entry_count(&db));
        assert_eq!(0, staging_entry_count(&db));
        Ok(())
    }

    #[test]
    fn large_blob_remove_deletes_chunks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_space(dir.path())?;
        let space = &*db;

        let staged = space.stage(&payload(24), CHUNK)?;
        assert!(commit_staged(&db, [4; 16], &staged)?);
        drop(staged);
        assert_eq!(3, chunk_entry_count(&db));

        let mut tx = db.write_tx()?;
        assert!(space.remove(&mut tx, [4; 16])?);
        tx.commit()??;

        assert!(!space.contains_key(&NoTx, [4; 16])?);
        assert_eq!(0, chunk_entry_count(&db));
        Ok(())
    }

    #[test]
    fn large_blob_failed_commit_reclaimed_live_upload_kept() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_space(dir.path())?;
        let space = &*db;

        // An upload still in flight must not be touched.
        let mut writer = space.writer(CHUNK)?;
        writer.write(&payload(9))?;

        // A commit whose transaction never lands leaves its marker behind, so the
        // last clone's drop reclaims the chunks.
        let staged = space.stage(&payload(20), CHUNK)?;
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        assert!(space.commit(&mut tx, [6; 16], &staged)?);
        drop(tx);
        assert_eq!(2, staging_entry_count(&db));
        assert_eq!(4, chunk_entry_count(&db));

        drop(staged);
        assert_eq!(1, staging_entry_count(&db));
        assert_eq!(1, chunk_entry_count(&db));

        drop(writer);
        assert_eq!(0, staging_entry_count(&db));
        assert_eq!(0, chunk_entry_count(&db));
        Ok(())
    }

    #[test]
    fn large_blob_commit_rejects_foreign_staged() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_test(DatabaseConfig::new(dir.path()), |group| {
            Ok((
                <TestSpace as StageSpace>::stage(group, "a", chunks())?,
                <TestSpace as StageSpace>::stage(group, "b", chunks())?,
            ))
        })?;
        let (space_a, space_b) = &*db;

        let staged = space_a.stage(&payload(20), CHUNK)?;
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        assert!(space_b.commit(&mut tx, [7; 16], &staged).is_err());
        drop(tx);
        Ok(())
    }

    #[test]
    fn large_blob_orphans_swept_on_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;

        {
            let db = open_space(dir.path())?;
            let space = &*db;

            let staged = space.stage(&payload(30), CHUNK)?;
            assert!(commit_staged(&db, [5; 16], &staged)?);
            drop(staged);

            // Simulate a crash mid-upload: chunks and marker on disk, no cleanup runs.
            // (Written raw rather than through a leaked writer, which would keep the
            // database handle alive and hold the file lock across the reopen.)
            let blob_id = [9u8; 16];
            let mut batch = OwnedWriteBatch::with_capacity(db.fjall().inner().clone(), 4);
            let (staging, chunks) = (&space.storage.staging, &space.storage.chunks);
            batch.insert(staging.keyspace().inner(), staging.stored(&blob_id), [0u8; 0]);
            batch.insert(chunks.keyspace().inner(), chunks.stored(&chunk_key(&blob_id, 0)), payload(8));
            batch.insert(chunks.keyspace().inner(), chunks.stored(&chunk_key(&blob_id, 1)), payload(8));
            batch.commit()?;

            assert_eq!(1, staging_entry_count(&db));
            db.persist(fjall::PersistMode::SyncAll)?;
        }

        let db = open_space(dir.path())?;
        assert_eq!(0, staging_entry_count(&db));
        assert_eq!(4, chunk_entry_count(&db));
        assert_eq!(Some(payload(30)), db.read_all(&NoTx, [5; 16])?);
        Ok(())
    }
}
