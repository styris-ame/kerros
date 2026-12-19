//! Blob spaces whose blobs live as long as something holds them.

use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use derive_where::derive_where;
use easy_rkyv::Rkyv;
use fjall::{OptimisticWriteTx, Slice};
use migrateable::HashedTypeDef;
use rkyv::api::high::{HighDeserializer, HighSerializer, HighValidator};
use rkyv::bytecheck::CheckBytes;
use rkyv::ser::allocator::ArenaHandle;
use rkyv::{Archive, Deserialize, Portable, Serialize, rancor};

use crate::database::{Gate, SpaceGroup, StageSpace};
use crate::placement::{Dedicated, Placement};
use crate::space::RawSpace;
use crate::space_type::{Declared, SpaceKind, SpaceType};
use crate::{
    BlobTx, ChunkSize, KeySource, LargeBlobReader, LargeBlobSpace, LargeBlobWriter, OverseerKey, OverseerValue, PartialBlob,
    Readable, SpaceKey, StagedBlob, ToKeySlice,
};

/// Holders or keys, each with the reasons of its hold
pub type HoldList<T, R> = Vec<(SpaceKey<T>, Vec<R>)>;

/// Reason type of a [`HeldBlobSpace`], implemented for every `PartialEq` type rkyv can archive
pub trait HoldReason:
    Sized
    + PartialEq
    + Archive<
        Archived: Portable
                      + Deserialize<Self, HighDeserializer<rancor::Error>>
                      + for<'a> CheckBytes<HighValidator<'a, rancor::Error>>,
    > + for<'a> Serialize<HighSerializer<Vec<u8>, ArenaHandle<'a>, rancor::Error>>
{
}

impl<T> HoldReason for T where
    T: PartialEq
        + Archive<
            Archived: Portable
                          + Deserialize<T, HighDeserializer<rancor::Error>>
                          + for<'a> CheckBytes<HighValidator<'a, rancor::Error>>,
        > + for<'a> Serialize<HighSerializer<Vec<u8>, ArenaHandle<'a>, rancor::Error>>
{
}

/// Variant of a held blob space's blobs, by name
///
/// A method given a variant its space doesn't list in [`HeldBlobOptions::blobs`] returns `Err`.
///
/// # Examples
///
/// ```
/// use kerros::{Dedicated, HeldBlobOptions, Variant};
///
/// const ORIGINAL: Variant = Variant::new("original");
/// const PREVIEW: Variant = Variant::new("preview");
///
/// let options = HeldBlobOptions {
///     blobs: vec![ORIGINAL, PREVIEW],
///     chunks: Dedicated::new(8 * 1024 * 1024).blob(Default::default()),
/// };
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant(&'static str);

impl Variant {
    /// Creates the variant named `name`.
    pub const fn new(name: &'static str) -> Self {
        Self(name)
    }

    /// Returns the name of the variant.
    pub const fn name(self) -> &'static str {
        self.0
    }
}

/// Space of blobs that exist as long as something holds them, each with named variants sharing its key and holds
///
/// A hold is a holder keeping the blob for one or more reasons. A blob is deleted with its last hold. A method that
/// returns `Err` may have written part of its change, and its transaction must be dropped.
#[derive_where(Clone)]
pub struct HeldBlobSpace<K, H, R> {
    variants: Vec<(Variant, LargeBlobSpace<K>)>,
    holds: RawSpace,
    held: RawSpace,
    gate: Arc<Gate>,
    _marker: PhantomData<fn() -> (H, R)>,
}

/// Options of a [`HeldBlobSpace`]
#[derive(Clone, Debug)]
pub struct HeldBlobOptions {
    /// The variants, like `[Variant::new("blobs"), Variant::new("originals")]`
    pub blobs: Vec<Variant>,
    /// Options of each variant's chunk keyspace, which needs [`Dedicated::blob`]
    pub chunks: Dedicated,
}

impl<K, H, R> crate::migration::HasVariants for HeldBlobSpace<K, H, R> {}

/// `part`, what follows a held blob space's own name in the name of one of its parts, under its variant's new name when
/// `variants`, each `(old, new)`, renames it. A variant's parts are `.{variant}.{part}`, and the space's `.holds` and
/// `.held` belong to no variant.
pub(crate) fn renamed_part(part: &str, variants: &[(&str, &str)]) -> Option<String> {
    let (variant, rest) = part.strip_prefix('.')?.split_once('.')?;
    let (_, new) = variants.iter().find(|(old, _)| *old == variant)?;
    Some(format!(".{new}.{rest}"))
}

#[cfg(feature = "overseer")]
impl<K, H, R> crate::overseer::SpaceHandle for HeldBlobSpace<K, H, R> {
    fn primary_part(&self) -> &RawSpace {
        &self.holds
    }
}

impl<K: HashedTypeDef, H: HashedTypeDef, R: HashedTypeDef> SpaceType for HeldBlobSpace<K, H, R> {
    const KIND: SpaceKind = SpaceKind::HeldBlob;
    const TYPE_HASHES: &'static [u128] = &[K::TYPE_HASH, H::TYPE_HASH, R::TYPE_HASH];
}

impl<K, H, R> StageSpace for HeldBlobSpace<K, H, R>
where
    K: KeySource<K> + HashedTypeDef + OverseerKey,
    H: KeySource<H> + HashedTypeDef + OverseerKey,
    R: HoldReason + HashedTypeDef + OverseerValue,
{
    type Options = HeldBlobOptions;

    /// Opens every variant as a [`LargeBlobSpace`] under `{name}.{variant}`, each with its chunks in a keyspace with
    /// `options.chunks`, plus `{name}.holds` and `{name}.held`, every part recorded as this space's type. Each write
    /// picks its own blob's chunk size.
    fn stage(group: &mut SpaceGroup, name: &str, options: HeldBlobOptions) -> Result<Self> {
        if options.blobs.is_empty() {
            bail!("`HeldBlobSpace` needs at least one variant");
        }
        if options.blobs.iter().map(|variant| variant.name()).collect::<HashSet<_>>().len() != options.blobs.len() {
            bail!("`HeldBlobSpace` variant names must be distinct");
        }
        if let Some(variant) =
            options.blobs.iter().map(|variant| variant.name()).find(|name| name.is_empty() || name.contains(['/', '.']))
        {
            bail!("`{variant}` isn't a variant name, which can't be empty or hold a '/' or a '.'");
        }

        // Overseer shows the variants as part of this space, not as blob spaces of their own
        let full_name = group.claim(name)?;
        let declared = Declared::of::<Self>();
        let variants = options
            .blobs
            .iter()
            .map(|&variant| {
                let parts = format!("{full_name}.{}", variant.name());
                let space = LargeBlobSpace::stage_parts(group, &parts, options.chunks.clone(), &declared)?;
                Ok((variant, space))
            })
            .collect::<Result<_>>()?;

        let space = Self {
            variants,
            holds: group.open_space(&format!("{full_name}.holds"), Placement::Shared, &declared)?,
            held: group.open_space(&format!("{full_name}.held"), Placement::Shared, &declared)?,
            gate: group.gate().clone(),
            _marker: PhantomData,
        };

        #[cfg(feature = "overseer")]
        {
            let variant_parts = space.variants.iter().flat_map(|(_, variant)| variant.parts());
            let parts = [&space.holds, &space.held].into_iter().chain(variant_parts).cloned().collect();
            group.register(name, crate::overseer::Registration::held_blob(&space, parts))?;
        }
        Ok(space)
    }
}

impl<K: KeySource<K>, H: KeySource<H>, R: HoldReason> HeldBlobSpace<K, H, R> {
    fn pair(key: impl ToKeySlice<K>, holder: impl ToKeySlice<H>) -> Pair {
        Pair {
            key: key.to_slice().to_vec(),
            holder: holder.to_slice().to_vec(),
        }
    }

    /// The blobs of `variant`, found by its name
    fn variant_space(&self, variant: Variant) -> Result<&LargeBlobSpace<K>> {
        self.variants
            .iter()
            .find_map(|(name, space)| (*name == variant).then_some(space))
            .ok_or_else(|| anyhow!("`{}` isn't one of this held blob space's variants", variant.name()))
    }

    /// Starts staging a blob of `variant` in chunks of `chunk_size`, as [`LargeBlobSpace::writer`] does.
    ///
    /// # Errors
    ///
    /// Will return `Err` if `variant` isn't one of the space's, or if the database is closed.
    pub fn writer(&self, variant: Variant, chunk_size: ChunkSize) -> Result<LargeBlobWriter> {
        self.variant_space(variant)?.writer(chunk_size)
    }

    /// Stages `bytes` as a blob of `variant`, as [`LargeBlobSpace::stage`] does.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if `variant` isn't one of the space's, or if the database is closed.
    pub fn stage(&self, variant: Variant, bytes: &[u8], chunk_size: ChunkSize) -> Result<StagedBlob> {
        self.variant_space(variant)?.stage(bytes, chunk_size)
    }

    /// Starts a partial blob of `variant`, as [`LargeBlobSpace::start_partial`] does.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if `variant` isn't one of the space's, or if the database is closed.
    pub fn start_partial(&self, variant: Variant, chunk_size: ChunkSize) -> Result<PartialBlob> {
        self.variant_space(variant)?.start_partial(chunk_size)
    }

    /// The variant that started `partial`, if it's from this opening of this space.
    fn partial_variant(&self, partial: &PartialBlob) -> Option<&LargeBlobSpace<K>> {
        self.variants.iter().map(|(_, space)| space).find(|space| space.owns(partial))
    }

    /// Appends `chunk` to `partial`, as [`LargeBlobSpace::append_partial`] does, returning `false` if `partial` belongs
    /// to another space.
    ///
    /// # Errors
    ///
    /// Will return `Err` as [`LargeBlobSpace::append_partial`] does.
    pub fn append_partial(&self, partial: &mut PartialBlob, chunk: &[u8]) -> Result<bool> {
        match self.partial_variant(partial) {
            Some(space) => space.append_partial(partial, chunk),
            None => Ok(false),
        }
    }

    /// Reads `partial`, as [`LargeBlobSpace::read_partial`] does, returning `None` if it belongs to another space.
    ///
    /// # Errors
    ///
    /// Will return `Err` as [`LargeBlobSpace::read_partial`] does.
    pub fn read_partial(&self, partial: &PartialBlob) -> Result<Option<Vec<u8>>> {
        match self.partial_variant(partial) {
            Some(space) => space.read_partial(partial),
            None => Ok(None),
        }
    }

    /// Finishes `partial` into a staged blob, as [`LargeBlobSpace::finish_partial`] does, returning `None` if it
    /// belongs to another space.
    ///
    /// # Errors
    ///
    /// Will return `Err` as [`LargeBlobSpace::finish_partial`] does.
    pub fn finish_partial(&self, partial: PartialBlob) -> Result<Option<StagedBlob>> {
        match self.partial_variant(&partial) {
            Some(space) => space.finish_partial(partial),
            None => Ok(None),
        }
    }

    /// Discards `partial`, as [`LargeBlobSpace::discard_partial`] does, unless it belongs to another space.
    ///
    /// # Errors
    ///
    /// Will return `Err` as [`LargeBlobSpace::discard_partial`] does.
    pub fn discard_partial(&self, partial: PartialBlob) -> Result<()> {
        match self.partial_variant(&partial) {
            Some(space) => space.discard_partial(partial),
            None => Ok(()),
        }
    }

    /// Commits the staged blobs under `key` with a hold, returning `true` if the blob is new.
    ///
    /// An existing blob keeps its variants and only gains the hold.
    ///
    /// # Errors
    ///
    /// Will return `Err` as [`LargeBlobSpace::commit`] and [`hold`](Self::hold) do, if `key` is new and nothing is
    /// staged, or if two blobs are of the same variant.
    pub fn commit_held(
        &self,
        tx: &mut impl BlobTx,
        key: impl ToKeySlice<K>,
        staged: &[&StagedBlob],
        holder: impl ToKeySlice<H>,
        reason: R,
    ) -> Result<bool> {
        let mut by_variant: Vec<Option<&StagedBlob>> = vec![None; self.variants.len()];
        for blob in staged {
            let index = self
                .variants
                .iter()
                .position(|(_, space)| space.staged_here(blob))
                .ok_or_else(|| anyhow!("Staged blob belongs to a different space or database instance"))?;
            if by_variant[index].replace(blob).is_some() {
                return Err(anyhow!("Two staged blobs for held blob variant '{}'", self.variants[index].0.name()));
            }
        }
        self.gate.ensure_open()?;

        let pair = Self::pair(key, holder);
        let blob_key = pair.blob_key::<K>();
        let is_new = !self.exists(&**tx, &blob_key)?;
        if is_new {
            if staged.is_empty() {
                return Err(anyhow!("Nothing staged to commit under a new held blob key"));
            }
            for ((_, space), blob) in self.variants.iter().zip(by_variant) {
                if let Some(blob) = blob
                    && !space.commit(tx, &blob_key, blob)?
                {
                    return Err(anyhow!("Held blob variant appeared under a key that had none"));
                }
            }
        }

        self.add_reason(tx, &pair, reason)?;
        Ok(is_new)
    }

    /// Adds a hold, returning `false` and writing nothing if the blob doesn't exist.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a hold doesn't encode or decode, or if `key` and `holder` together
    /// are too long to store.
    #[must_use = "false means the blob doesn't exist and nothing was held"]
    pub fn hold(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<K>,
        holder: impl ToKeySlice<H>,
        reason: R,
    ) -> Result<bool> {
        let pair = Self::pair(key, holder);
        if !self.exists(&*tx, &pair.blob_key())? {
            return Ok(false);
        }
        self.add_reason(tx, &pair, reason)?;
        Ok(true)
    }

    /// Removes a hold, returning `true` if it existed. The blob is deleted with its last hold.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if a hold doesn't encode or decode.
    pub fn release(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<K>,
        holder: impl ToKeySlice<H>,
        reason: &R,
    ) -> Result<bool> {
        self.update_hold(tx, &Self::pair(key, holder), |reasons| {
            let held = reasons.len();
            reasons.retain(|kept| kept != reason);
            reasons.len() != held
        })
    }

    /// Replaces `holder`'s reason `old` on `key` with `new` in one write, returning `false` and writing nothing if the
    /// blob doesn't exist.
    ///
    /// The blob is kept even if `old` was its last hold.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a hold doesn't encode or decode, or if `key` and `holder` together
    /// are too long to store.
    #[must_use = "false means the blob doesn't exist and nothing was held"]
    pub fn rehold(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<K>,
        holder: impl ToKeySlice<H>,
        old: &R,
        new: R,
    ) -> Result<bool> {
        let pair = Self::pair(key, holder);
        if !self.exists(&*tx, &pair.blob_key())? {
            return Ok(false);
        }
        if *old == new {
            return Ok(true);
        }

        self.update_hold(tx, &pair, |reasons| {
            let held = reasons.len();
            reasons.retain(|kept| kept != old);
            let released = reasons.len() != held;
            let added = !reasons.contains(&new);
            if added {
                reasons.push(new);
            }
            released || added
        })?;
        Ok(true)
    }

    /// Removes every hold of `holder`, as [`release`](Self::release) does.
    ///
    /// Must run in the transaction that deletes the holder.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if a stored hold doesn't decode.
    pub fn release_all(&self, tx: &mut OptimisticWriteTx, holder: impl ToKeySlice<H>) -> Result<()> {
        let holder = holder.to_slice().to_vec();
        for key in self.held_keys(&*tx, &holder)? {
            self.set_hold(
                tx,
                &Pair {
                    key,
                    holder: holder.clone(),
                },
                &[],
            )?;
        }
        Ok(())
    }

    /// Returns every holder of `key`, with its reasons.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if a stored hold doesn't decode.
    pub fn holds(&self, tx: &impl Readable, key: impl ToKeySlice<K>) -> Result<HoldList<H, R>> {
        let key = key.to_slice();
        let mut holds = Vec::new();
        for entry in self.raw_holds(tx, &key) {
            let (holds_key, value) = entry?;
            if let Some((holder, stored)) = Self::decode_hold(&key, &holds_key, &value)? {
                holds.push((SpaceKey::new(holder), stored.reasons::<R>()?));
            }
        }
        Ok(holds)
    }

    /// The stored `holds` entries under the key encoded as `key`, which also include the holds of any key whose
    /// encoding merely starts with this one's. [`decode_hold`](Self::decode_hold) tells them apart.
    pub(crate) fn raw_holds(&self, tx: &impl Readable, key: &[u8]) -> impl Iterator<Item = fjall::Result<(Vec<u8>, Slice)>> {
        self.holds.scan(tx, key).map(|guard| {
            let (stored, value) = guard.into_inner()?;
            Ok((self.holds.body(&stored).to_vec(), value))
        })
    }

    /// Whether one of [`raw_holds`](Self::raw_holds)' entries belongs to the blob whose key is encoded as `key`, from
    /// its stored key length alone, or `None` when the value is too short to say.
    #[cfg(feature = "overseer")]
    pub(crate) fn hold_belongs(key: &[u8], value: &[u8]) -> Option<bool> {
        Some(decode_len(value).ok()? == key.len())
    }

    /// One of [`raw_holds`](Self::raw_holds)' entries as the holder's encoding and its stored reasons,
    /// or `None` when it belongs to another blob.
    pub(crate) fn decode_hold(key: &[u8], holds_key: &[u8], value: &[u8]) -> Result<Option<(Slice, StoredHold)>> {
        let stored = StoredHold::decode(value)?;
        if stored.key_len != key.len() {
            return Ok(None);
        }
        let holder = holds_key.get(key.len()..).ok_or_else(|| anyhow!("Held blob hold is outside its key's prefix"))?;
        Ok(Some((Slice::from(holder), stored)))
    }

    /// Every variant and its space, in the order the space was staged with them.
    #[cfg(feature = "overseer")]
    pub(crate) fn variant_spaces(&self) -> impl Iterator<Item = (Variant, &LargeBlobSpace<K>)> {
        self.variants.iter().map(|(variant, space)| (*variant, space))
    }

    /// Whether the holder encoded as `holder` holds any blob, read through `tx`.
    #[cfg(feature = "overseer")]
    pub(crate) fn has_holds(&self, tx: &impl Readable, holder: &[u8]) -> Result<bool> {
        for guard in self.held.scan(tx, holder) {
            // A holder whose encoding merely starts with this one's is someone else.
            if decode_len(&guard.value()?)? == holder.len() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Returns every blob `holder` holds, with its reasons.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if a stored hold doesn't decode or is missing from the index.
    pub fn held_by(&self, tx: &impl Readable, holder: impl ToKeySlice<H>) -> Result<HoldList<K, R>> {
        let holder = holder.to_slice().to_vec();
        let mut held = Vec::new();
        for key in self.held_keys(tx, &holder)? {
            let pair = Pair {
                key,
                holder: holder.clone(),
            };
            let reasons =
                self.read_hold(tx, &pair.holds_key())?.ok_or_else(|| anyhow!("Held blob index entry has no matching hold"))?;
            held.push((pair.blob_key(), reasons));
        }
        Ok(held)
    }

    /// Opens a reader over `variant` of the blob under `key`, if it exists.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the manifest doesn't decode, or if `variant` isn't one of the space's.
    pub fn reader(&self, tx: &impl Readable, key: impl ToKeySlice<K>, variant: Variant) -> Result<Option<LargeBlobReader>> {
        self.variant_space(variant)?.reader(tx, key)
    }

    /// Returns the size in bytes of `variant` of the blob under `key`, if it exists.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the manifest doesn't decode, or if `variant` isn't one of the space's.
    pub fn size_of(&self, tx: &impl Readable, key: impl ToKeySlice<K>, variant: Variant) -> Result<Option<u64>> {
        self.variant_space(variant)?.size_of(tx, key)
    }

    /// Whether any variant of the blob exists. Reading every manifest key inside the transaction puts
    /// them in its conflict set, so a concurrent release of the blob conflicts with what this decides.
    fn exists(&self, tx: &impl Readable, key: &SpaceKey<K>) -> Result<bool> {
        for (_, space) in &self.variants {
            if space.contains_key(tx, key)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether anything still holds the blob whose key is encoded as `key`. The prefix scan joins the
    /// transaction's conflict set, so a hold added concurrently conflicts with a release that saw none.
    fn is_held(&self, tx: &impl Readable, key: &[u8]) -> Result<bool> {
        for guard in self.holds.scan(tx, key) {
            if StoredHold::decode(&guard.value()?)?.key_len == key.len() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The encodings of every blob key the holder encoded as `holder` holds, from the holder index.
    fn held_keys(&self, tx: &impl Readable, holder: &[u8]) -> Result<Vec<Vec<u8>>> {
        let mut keys = Vec::new();
        for guard in self.held.scan(tx, holder) {
            let (held_key, value) = guard.into_inner()?;
            // A holder whose encoding merely starts with this one's is someone else.
            if decode_len(&value)? != holder.len() {
                continue;
            }
            keys.push(self.held.body(&held_key)[holder.len()..].to_vec());
        }
        Ok(keys)
    }

    fn read_hold(&self, tx: &impl Readable, holds_key: &[u8]) -> Result<Option<Vec<R>>> {
        match self.holds.get(tx, holds_key)? {
            Some(value) => Ok(Some(StoredHold::decode(&value)?.reasons::<R>()?)),
            None => Ok(None),
        }
    }

    fn add_reason(&self, tx: &mut OptimisticWriteTx, pair: &Pair, reason: R) -> Result<()> {
        self.update_hold(tx, pair, |reasons| {
            let added = !reasons.contains(&reason);
            if added {
                reasons.push(reason);
            }
            added
        })?;
        Ok(())
    }

    /// Reads the pair's reasons inside the transaction, so a concurrent change to the same hold
    /// conflicts, lets `update` change them, and stores the result if `update` says it changed
    /// anything. Returns that.
    fn update_hold(&self, tx: &mut OptimisticWriteTx, pair: &Pair, update: impl FnOnce(&mut Vec<R>) -> bool) -> Result<bool> {
        let mut reasons = self.read_hold(&*tx, &pair.holds_key())?.unwrap_or_default();
        if !update(&mut reasons) {
            return Ok(false);
        }
        self.set_hold(tx, pair, &reasons)?;
        Ok(true)
    }

    /// The one place holds are written. Stores `reasons` as the pair's hold in both keyspaces, or with
    /// none left removes it from both, along with every variant once nothing else holds the blob.
    fn set_hold(&self, tx: &mut OptimisticWriteTx, pair: &Pair, reasons: &[R]) -> Result<()> {
        if !reasons.is_empty() {
            self.holds.insert(tx, &pair.holds_key(), encode_hold(pair.key.len(), reasons)?)?;
            self.held.insert(tx, &pair.held_key(), encode_len(pair.holder.len())?)?;
            return Ok(());
        }

        self.holds.remove(tx, &pair.holds_key());
        self.held.remove(tx, &pair.held_key());
        if !self.is_held(&*tx, &pair.key)? {
            let key = pair.blob_key::<K>();
            for (_, space) in &self.variants {
                space.remove(tx, &key)?;
            }
        }
        Ok(())
    }
}

/// A blob key and a holder, each as its encoding
struct Pair {
    key: Vec<u8>,
    holder: Vec<u8>,
}

impl Pair {
    fn holds_key(&self) -> Vec<u8> {
        [&self.key[..], &self.holder[..]].concat()
    }

    fn held_key(&self) -> Vec<u8> {
        [&self.holder[..], &self.key[..]].concat()
    }

    /// The key as its variants' manifests take it
    fn blob_key<K: KeySource<K>>(&self) -> SpaceKey<K> {
        SpaceKey::new(Slice::from(&self.key[..]))
    }
}

fn encode_len(len: usize) -> Result<[u8; 2]> {
    Ok(u16::try_from(len).map_err(|_| anyhow!("Held blob key or holder of {len} bytes is too long"))?.to_be_bytes())
}

fn decode_len(raw: &[u8]) -> Result<usize> {
    match raw {
        [high, low, ..] => Ok(u16::from_be_bytes([*high, *low]).into()),
        _ => Err(anyhow!("Invalid held blob length of {} bytes", raw.len())),
    }
}

/// A `holds` value: the length of the key's encoding (where the holder starts in the entry's key), and each reason
/// as its own rkyv buffer, all in one rkyv `Vec<Vec<u8>>`.
pub(crate) struct StoredHold {
    key_len: usize,
    reasons: Vec<Vec<u8>>,
}

impl StoredHold {
    pub(crate) fn reasons<R: HoldReason>(&self) -> Result<Vec<R>> {
        self.reasons.iter().map(|reason| Rkyv::deserialize_untrusted(reason)).collect()
    }

    fn decode(raw: &[u8]) -> Result<Self> {
        Ok(Self {
            key_len: decode_len(raw)?,
            reasons: Rkyv::deserialize_untrusted(&raw[2..])?,
        })
    }

    fn encode(&self) -> Result<Vec<u8>> {
        Ok([&encode_len(self.key_len)?[..], &Rkyv::serialize(&self.reasons)?].concat())
    }
}

fn encode_hold<R: HoldReason>(key_len: usize, reasons: &[R]) -> Result<Vec<u8>> {
    StoredHold {
        key_len,
        reasons: reasons.iter().map(Rkyv::serialize).collect::<Result<_>>()?,
    }
    .encode()
}
