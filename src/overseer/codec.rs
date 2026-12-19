use std::any::Any;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use anyhow::{Result, anyhow};
use easy_rkyv::Rkyv;
use fjall::{OptimisticWriteTx, Snapshot};
use zerompk::Value;

use crate::large_blob_space::BlobManifest;
use crate::overseer::catalog::{
    OverseerKey, OverseerStoreValue, OverseerValue, Registration, SpaceKind, SpaceTypes, TypeSlot, from_value, to_value,
};
use crate::space::RawSpace;
use crate::{HeldBlobSpace, HoldReason, KeySource, LargeBlobReader, LargeBlobSpace, RkyvValue, Variant};

/// How a stored key reads back.
#[derive(Debug, PartialEq)]
pub(crate) enum KeyRead {
    Decoded(Value<'static>),
    Undecodable(String),
}

/// How a stored value reads back. A value its type can't read flags its row as corrupt, and never
/// fails the page the row is on.
#[derive(Debug, PartialEq)]
pub(crate) enum ValueRead {
    Decoded(Value<'static>),
    Corrupt(String),
    /// Only identified, since the reader didn't ask for the value
    Unread,
}

impl ValueRead {
    fn decode(context: &ReadContext<'_>, decode: impl FnOnce() -> Result<Value<'static>>) -> Self {
        if !context.decode {
            return Self::Unread;
        }
        match guarded(decode) {
            Ok(value) => Self::Decoded(value),
            Err(error) => Self::Corrupt(format!("{error:#}")),
        }
    }
}

/// A row's value as read, with what identifies its content: an etag that changes whenever the
/// value does, and its size, which for blobs is the blob's.
pub(crate) struct RowValue {
    pub(crate) value: ValueRead,
    pub(crate) etag: [u8; 16],
    pub(crate) size: u64,
}

impl RowValue {
    /// A value identified by its stored bytes.
    pub(crate) fn of_bytes(stored: &[u8], value: ValueRead) -> Self {
        Self {
            value,
            etag: etag_of(stored),
            size: stored.len() as u64,
        }
    }

    /// A blob row identified by its manifest's blob id and size, or by the manifest's bytes when it
    /// doesn't decode.
    fn of_manifest(stored: &[u8], value: impl FnOnce(&BlobManifest) -> ValueRead) -> Self {
        match BlobManifest::decode(stored) {
            Ok(manifest) => Self {
                value: value(&manifest),
                etag: manifest.blob_id,
                size: manifest.total_len,
            },
            Err(error) => Self::of_bytes(stored, ValueRead::Corrupt(format!("{error:#}"))),
        }
    }
}

/// The etag of a row stored as these bytes, an xxh3-128 hash of them.
pub(crate) fn etag_of(stored: &[u8]) -> [u8; 16] {
    xxhash_rust::xxh3::xxh3_128(stored).to_be_bytes()
}

/// Runs code that converts stored bytes, turning a panic in a type's own conversion (a hand-written
/// `TryFrom` or decode) into an error, so bad bytes can't take a request down.
fn guarded<T>(convert: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(convert))
        .unwrap_or_else(|panic| Err(anyhow!("Conversion panicked: {}", panic_message(&*panic))))
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

/// What reading a value can need besides its bytes: the snapshot the row came from, for kinds whose
/// row spans other parts, how many holds to show per held blob, and whether to decode the
/// value at all or only work out its etag and size.
pub(crate) struct ReadContext<'a> {
    pub(crate) snapshot: &'a Snapshot,
    pub(crate) max_holds: usize,
    pub(crate) decode: bool,
}

/// Turns one space's stored keys and values into schema-less values and back, through the types the
/// space was opened with. Bad stored bytes never fail a read, they read as undecodable or corrupt,
/// and only a failing storage read is an error. Each encode either succeeds completely or fails, so
/// nothing half-encoded can be written.
pub(crate) trait RowCodec: Send + Sync {
    fn read_key(&self, stored: &[u8]) -> KeyRead;
    /// The full key, the stored key without the space's id.
    fn encode_key(&self, key: &Value<'_>) -> Result<Vec<u8>>;
    /// Reads a row's value. A value its type can't read reads as corrupt.
    fn read_value(&self, context: &ReadContext<'_>, stored_key: &[u8], stored: &[u8]) -> fjall::Result<RowValue>;
    /// The value as the space's own writes store it, byte for byte.
    fn encode_value(&self, value: &Value<'_>) -> Result<Vec<u8>>;
    /// For an alias, the target's key as stored, which is the whole value.
    fn target_body<'a>(&self, stored: &'a [u8]) -> Option<&'a [u8]>;
    /// The key `body` holds, a stored key without the space's id, written back out by its type, which hands
    /// `prefixes` every prefix it generates for it
    fn reencode_key(&self, body: &[u8], prefixes: &mut dyn FnMut(&[u8])) -> Result<Vec<u8>>;
    /// [`reencode_key`](Self::reencode_key) for an alias's value, `body` being the target's key. Fails for any other
    /// kind of space.
    fn reencode_target(&self, body: &[u8], prefixes: &mut dyn FnMut(&[u8])) -> Result<Vec<u8>>;
}

/// The value half of a [`RowCodec`].
trait Values: Send + Sync + 'static {
    /// `key` is the row's key without the space's id.
    fn read(&self, context: &ReadContext<'_>, key: &[u8], stored: &[u8]) -> fjall::Result<RowValue>;
    fn encode(&self, value: &Value<'_>) -> Result<Vec<u8>>;
    fn target_body<'a>(&self, _stored: &'a [u8]) -> Option<&'a [u8]> {
        None
    }
    fn reencode_target(&self, _body: &[u8], _prefixes: &mut dyn FnMut(&[u8])) -> Result<Vec<u8>> {
        Err(anyhow!("Only an alias's values are keys"))
    }
}

struct Codec<K, V> {
    values: V,
    _key: PhantomData<fn() -> K>,
}

impl<K: OverseerKey, V: Values> RowCodec for Codec<K, V> {
    fn read_key(&self, stored: &[u8]) -> KeyRead {
        match guarded(|| K::raw_to_value(stored)) {
            Ok(key) => KeyRead::Decoded(key),
            Err(error) => KeyRead::Undecodable(format!("{error:#}")),
        }
    }

    fn encode_key(&self, key: &Value<'_>) -> Result<Vec<u8>> {
        guarded(|| K::value_to_raw(key))
    }

    fn read_value(&self, context: &ReadContext<'_>, stored_key: &[u8], stored: &[u8]) -> fjall::Result<RowValue> {
        self.values.read(context, stored_key, stored)
    }

    fn encode_value(&self, value: &Value<'_>) -> Result<Vec<u8>> {
        guarded(|| self.values.encode(value))
    }

    fn target_body<'a>(&self, stored: &'a [u8]) -> Option<&'a [u8]> {
        self.values.target_body(stored)
    }

    fn reencode_key(&self, body: &[u8], prefixes: &mut dyn FnMut(&[u8])) -> Result<Vec<u8>> {
        guarded(|| K::reencode(body, prefixes))
    }

    fn reencode_target(&self, body: &[u8], prefixes: &mut dyn FnMut(&[u8])) -> Result<Vec<u8>> {
        guarded(|| self.values.reencode_target(body, prefixes))
    }
}

/// Values as checked rkyv, never trusted.
struct RkyvValues<V>(PhantomData<fn() -> V>);

impl<V: OverseerValue + RkyvValue> Values for RkyvValues<V> {
    fn read(&self, context: &ReadContext<'_>, _: &[u8], stored: &[u8]) -> fjall::Result<RowValue> {
        let value = ValueRead::decode(context, || to_value(&Rkyv::deserialize_untrusted::<V>(stored)?));
        Ok(RowValue::of_bytes(stored, value))
    }

    fn encode(&self, value: &Value<'_>) -> Result<Vec<u8>> {
        Rkyv::serialize(&from_value::<V>(value)?)
    }
}

/// Values through the type's own `TryFrom<Slice>` and `TryInto<Slice>`, or plain bytes.
struct StoreValues<V, M>(PhantomData<fn() -> (V, M)>);

impl<M: 'static, V: OverseerStoreValue<M>> Values for StoreValues<V, M> {
    fn read(&self, context: &ReadContext<'_>, _: &[u8], stored: &[u8]) -> fjall::Result<RowValue> {
        let value = ValueRead::decode(context, || V::stored_to_value(stored));
        Ok(RowValue::of_bytes(stored, value))
    }

    fn encode(&self, value: &Value<'_>) -> Result<Vec<u8>> {
        V::value_to_stored(value)
    }
}

/// Values that are keys of the target space, stored as the target stores them, exactly as the alias's
/// `insert` does whatever key it's given, so a value Overseer wrote is the same bytes the app would.
struct AliasValues<V>(PhantomData<fn() -> V>);

impl<V: OverseerKey> Values for AliasValues<V> {
    fn read(&self, context: &ReadContext<'_>, _: &[u8], stored: &[u8]) -> fjall::Result<RowValue> {
        let value = ValueRead::decode(context, || V::raw_to_value(stored));
        Ok(RowValue::of_bytes(stored, value))
    }

    fn target_body<'a>(&self, stored: &'a [u8]) -> Option<&'a [u8]> {
        Some(stored)
    }

    fn encode(&self, value: &Value<'_>) -> Result<Vec<u8>> {
        V::value_to_raw(value)
    }

    fn reencode_target(&self, body: &[u8], prefixes: &mut dyn FnMut(&[u8])) -> Result<Vec<u8>> {
        V::reencode(body, prefixes)
    }
}

fn manifest_value(manifest: &BlobManifest, with_chunk_size: bool) -> Value<'static> {
    let mut fields = vec![(Value::from("size"), Value::from(manifest.total_len))];
    if with_chunk_size {
        fields.push((Value::from("chunk_size"), Value::from(manifest.chunk_size)));
    }
    fields.push((Value::from("chunk_count"), Value::from(manifest.chunk_count())));
    fields.push((Value::from("blob_id"), Value::from(manifest.blob_id.to_vec())));
    Value::Map(fields)
}

fn not_writable(kind: &str) -> Result<Vec<u8>> {
    Err(anyhow!("{kind} rows can't be written through Overseer"))
}

/// A blob row is its manifest. Blobs can only be deleted.
struct BlobValues;

impl Values for BlobValues {
    fn read(&self, _: &ReadContext<'_>, _: &[u8], stored: &[u8]) -> fjall::Result<RowValue> {
        Ok(RowValue::of_manifest(stored, |manifest| ValueRead::Decoded(manifest_value(manifest, true))))
    }

    fn encode(&self, _: &Value<'_>) -> Result<Vec<u8>> {
        not_writable("Blob")
    }
}

/// A held blob row is every variant's manifest and the holds, read from the space's own parts.
struct HeldValues<K, H, R> {
    space: HeldBlobSpace<K, H, R>,
}

impl<K: OverseerKey, H: OverseerKey, R: HoldReason + OverseerValue> Values for HeldValues<K, H, R> {
    fn read(&self, context: &ReadContext<'_>, key: &[u8], _: &[u8]) -> fjall::Result<RowValue> {
        // Everything is read before anything is decoded, so only storage errors fail the read
        let mut manifests = Vec::new();
        for (variant, space) in self.space.variant_spaces() {
            manifests.push((variant.name(), space.manifests().get(context.snapshot, key)?));
        }
        // Every hold is counted, but only the shown ones are kept, so a blob with many holds costs
        // no more memory than one with the most a row shows. A row that's only identified skips them.
        let mut holds = Vec::new();
        let mut hold_count = 0_u64;
        let mut unreadable = false;
        let shown_holds = context.decode.then(|| self.space.raw_holds(context.snapshot, key));
        for entry in shown_holds.into_iter().flatten() {
            let (holds_key, value) = entry?;
            let belongs = HeldBlobSpace::<K, H, R>::hold_belongs(key, &value);
            if belongs == Some(false) {
                continue;
            }
            hold_count += 1;
            if holds.len() < context.max_holds {
                holds.push((holds_key, value));
            } else if belongs.is_none() {
                unreadable = true;
            }
        }

        // The etag covers every variant's blob id, or its manifest's bytes when that doesn't decode
        let mut etag = xxhash_rust::xxh3::Xxh3::new();
        let mut size = 0;
        for (_, manifest) in &manifests {
            let Some(raw) = manifest else {
                etag.update(&[0]);
                continue;
            };
            etag.update(&[1]);
            match BlobManifest::decode(raw) {
                Ok(manifest) => {
                    etag.update(&manifest.blob_id);
                    size += manifest.total_len;
                }
                Err(_) => etag.update(raw),
            }
        }

        let value = ValueRead::decode(context, || {
            let mut variants = Vec::with_capacity(manifests.len());
            for (name, manifest) in &manifests {
                let manifest = match manifest {
                    Some(raw) => manifest_value(&BlobManifest::decode(raw)?, false),
                    None => Value::Nil,
                };
                variants.push((Value::from(name.to_string()), manifest));
            }

            if unreadable {
                return Err(anyhow!("One of the blob's holds is too short to read"));
            }
            let mut shown = Vec::with_capacity(holds.len());
            for (holds_key, value) in &holds {
                let (holder, stored) = HeldBlobSpace::<K, H, R>::decode_hold(key, holds_key, value)?
                    .ok_or_else(|| anyhow!("A hold belongs to another blob"))?;
                let reasons = stored.reasons::<R>()?.iter().map(to_value).collect::<Result<_>>()?;
                shown.push(Value::Array(vec![H::raw_to_value(&holder)?, Value::Array(reasons)]));
            }

            Ok(Value::Map(vec![
                (Value::from("variants"), Value::Map(variants)),
                (Value::from("holds"), Value::Array(shown)),
                (Value::from("hold_count"), Value::from(hold_count)),
            ]))
        });
        Ok(RowValue {
            value,
            etag: etag.digest128().to_be_bytes(),
            size,
        })
    }

    fn encode(&self, _: &Value<'_>) -> Result<Vec<u8>> {
        not_writable("Held blob")
    }
}

/// Opens a blob space's blobs by their full key, for downloads and deletes.
pub(crate) trait BlobSource: Send + Sync {
    /// `variant` indexes a held blob space's variants, and is `None` for a plain blob space.
    fn reader(&self, snapshot: &Snapshot, stored_key: &[u8], variant: Option<usize>) -> Result<Option<LargeBlobReader>>;
    /// The held blob space's variant at `index`, which `blob_meta` is given.
    fn variant(&self, index: usize) -> Option<Variant>;
    /// Removes the blob under `stored_key` in `tx`. Only plain blob spaces allow it, since held
    /// blobs go when the app releases their last hold.
    fn remove(&self, _tx: &mut OptimisticWriteTx, _stored_key: &[u8]) -> Result<()> {
        Err(anyhow!("Only plain blob spaces can delete their blobs"))
    }
    /// Whether the holder encoded as `holder` holds any blob here, read through `tx`. Only held
    /// blob spaces have holders.
    fn holds_anything(&self, _tx: &OptimisticWriteTx, _holder: &[u8]) -> Result<bool> {
        Ok(false)
    }
}

impl<K: KeySource<K> + 'static> BlobSource for LargeBlobSpace<K> {
    fn reader(&self, snapshot: &Snapshot, stored_key: &[u8], variant: Option<usize>) -> Result<Option<LargeBlobReader>> {
        match variant {
            None => self.reader_at(snapshot, stored_key),
            Some(_) => Err(anyhow!("A plain blob space has no variants")),
        }
    }

    fn variant(&self, _: usize) -> Option<Variant> {
        None
    }

    /// A manifest that doesn't decode can't name its chunks, so only the manifest goes, and its
    /// chunks stay behind as dead weight.
    fn remove(&self, tx: &mut OptimisticWriteTx, stored_key: &[u8]) -> Result<()> {
        let manifest = self.manifests().get(&*tx, stored_key)?;
        if manifest.is_some_and(|raw| BlobManifest::decode(&raw).is_err()) {
            self.manifests().remove(tx, stored_key);
        } else {
            self.remove_at(tx, stored_key)?;
        }
        Ok(())
    }
}

impl<K: OverseerKey, H: OverseerKey, R: HoldReason + 'static> BlobSource for HeldBlobSpace<K, H, R> {
    fn reader(&self, snapshot: &Snapshot, stored_key: &[u8], variant: Option<usize>) -> Result<Option<LargeBlobReader>> {
        let space = variant
            .and_then(|index| self.variant_spaces().nth(index))
            .ok_or_else(|| anyhow!("A held blob download needs one of the space's variants"))?;
        space.1.reader_at(snapshot, stored_key)
    }

    fn variant(&self, index: usize) -> Option<Variant> {
        self.variant_spaces().nth(index).map(|(variant, _)| variant)
    }

    fn holds_anything(&self, tx: &OptimisticWriteTx, holder: &[u8]) -> Result<bool> {
        self.has_holds(tx, holder)
    }
}

fn key_types<K: OverseerKey>() -> SpaceTypes {
    SpaceTypes {
        key: TypeSlot::of::<K>(),
        value: None,
        holder: None,
        reason: None,
    }
}

fn row_types<K: OverseerKey, V: specta::Type + 'static>() -> SpaceTypes {
    SpaceTypes {
        value: Some(TypeSlot::of::<V>()),
        ..key_types::<K>()
    }
}

fn store_types<K: OverseerKey, V: OverseerStoreValue<M>, M>() -> SpaceTypes {
    SpaceTypes {
        value: Some(TypeSlot::of_store_value::<V, M>()),
        ..key_types::<K>()
    }
}

impl Registration {
    fn new<K: OverseerKey, V: Values>(
        kind: SpaceKind,
        parts: Vec<RawSpace>,
        rows: Vec<RawSpace>,
        values: V,
        types: SpaceTypes,
    ) -> Self {
        Self {
            kind,
            parts,
            rows,
            codec: Arc::new(Codec::<K, V> {
                values,
                _key: PhantomData,
            }),
            blobs: None,
            types,
        }
    }

    /// A space of one part, whose rows are its own
    fn single<K: OverseerKey, V: Values>(kind: SpaceKind, raw: &RawSpace, values: V, types: SpaceTypes) -> Self {
        Self::new::<K, _>(kind, vec![raw.clone()], vec![raw.clone()], values, types)
    }

    pub(crate) fn rkyv<K: OverseerKey, V: OverseerValue + RkyvValue>(raw: &RawSpace) -> Self {
        Self::single::<K, _>(SpaceKind::Rkyv, raw, RkyvValues::<V>(PhantomData), row_types::<K, V>())
    }

    pub(crate) fn store<K: OverseerKey, V: OverseerStoreValue<M>, M: 'static>(raw: &RawSpace) -> Self {
        Self::single::<K, _>(SpaceKind::Store, raw, StoreValues::<V, M>(PhantomData), store_types::<K, V, M>())
    }

    pub(crate) fn alias<K: OverseerKey, V: OverseerKey>(raw: &RawSpace) -> Self {
        Self::single::<K, _>(SpaceKind::Alias, raw, AliasValues::<V>(PhantomData), row_types::<K, V>())
    }

    /// A blob space's rows are its manifests.
    pub(crate) fn blob<K: OverseerKey>(space: &LargeBlobSpace<K>) -> Self {
        Self {
            blobs: Some(Arc::new(space.clone())),
            ..Self::new::<K, _>(
                SpaceKind::Blob,
                space.parts().into_iter().cloned().collect(),
                vec![space.manifests().clone()],
                BlobValues,
                key_types::<K>(),
            )
        }
    }

    /// `parts` start with the holds and the holder index, then every variant's own parts. A held blob's
    /// rows are the keys any variant has a manifest under.
    pub(crate) fn held_blob<K, H, R>(space: &HeldBlobSpace<K, H, R>, parts: Vec<RawSpace>) -> Self
    where
        K: OverseerKey,
        H: OverseerKey,
        R: HoldReason + OverseerValue,
    {
        let kind = SpaceKind::HeldBlob {
            variants: space.variant_spaces().map(|(variant, _)| variant.name().to_owned()).collect(),
        };
        let rows = space.variant_spaces().map(|(_, variant)| variant.manifests().clone()).collect();
        let types = SpaceTypes {
            holder: Some(TypeSlot::of::<H>()),
            reason: Some(TypeSlot::of::<R>()),
            ..key_types::<K>()
        };
        let values = HeldValues {
            space: space.clone(),
        };
        Self {
            blobs: Some(Arc::new(space.clone())),
            ..Self::new::<K, _>(kind, parts, rows, values, types)
        }
    }
}
