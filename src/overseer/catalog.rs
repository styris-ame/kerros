use std::any::TypeId;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use fjall::{Slice, Snapshot};
use specta::Types;
use specta::datatype::DataType;
use zerompk::{FromMessagePackOwned, ToMessagePack, Value};

use crate::overseer::codec::{BlobSource, RowCodec};
use crate::space::RawSpace;
use crate::{AliasSpace, HeldBlobSpace, KeySource, LargeBlobSpace, ToKeySlice, Variant};

pub(crate) mod sealed {
    use anyhow::Result;
    use zerompk::Value;

    use crate::space::RawSpace;

    /// How Overseer turns a stored key into a value and back. Only kerros implements it, so
    /// the two directions can't disagree.
    pub trait KeyCodec {
        fn raw_to_value(raw: &[u8]) -> Result<Value<'static>>;
        fn value_to_raw(value: &Value<'_>) -> Result<Vec<u8>>;
    }

    /// Gives the catalog the part that identifies a space, the first one it registered, which it knows by where it
    /// lives: its tree and id.
    pub trait SpaceHandle {
        fn primary_part(&self) -> &RawSpace;
    }

    /// How Overseer turns a store space's stored value into a value and back, and describes it.
    pub trait StoreValueCodec<M> {
        fn stored_to_value(stored: &[u8]) -> Result<Value<'static>>;
        fn value_to_stored(value: &Value<'_>) -> Result<Vec<u8>>;
        fn definition(types: &mut specta::Types) -> specta::datatype::DataType;
    }
}

impl<T> sealed::KeyCodec for T
where
    T: KeySource<T> + ToKeySlice<T> + FromMessagePackOwned,
    for<'a> <T as KeySource<T>>::GetType<'a>: ToMessagePack,
{
    fn raw_to_value(raw: &[u8]) -> Result<Value<'static>> {
        to_value(&T::try_decode(raw)?)
    }

    fn value_to_raw(value: &Value<'_>) -> Result<Vec<u8>> {
        Ok(from_value::<T>(value)?.try_to_slice()?.to_vec())
    }
}

/// Key type Overseer can show and write
///
/// Implemented for every key type with zerompk's two traits and `specta::Type`, and `ToMessagePack` on its borrowed
/// form.
pub trait OverseerKey: sealed::KeyCodec + KeySource<Self> + specta::Type + Sized + 'static {}

impl<T: sealed::KeyCodec + KeySource<T> + specta::Type + 'static> OverseerKey for T {}

/// Value type Overseer can show and write, implemented for every type with zerompk's two traits and `specta::Type`
pub trait OverseerValue: ToMessagePack + FromMessagePackOwned + specta::Type + 'static {}

impl<T: ToMessagePack + FromMessagePackOwned + specta::Type + 'static> OverseerValue for T {}

/// Value of a [`StoreSpace`](crate::StoreSpace) Overseer can show and write, either an [`OverseerValue`] or a `Slice`
/// shown as binary
///
/// `M` is inferred.
pub trait OverseerStoreValue<M>: sealed::StoreValueCodec<M> + 'static {}

impl<M, T: sealed::StoreValueCodec<M> + 'static> OverseerStoreValue<M> for T {}

/// Marker of an [`OverseerStoreValue`] that is an [`OverseerValue`]
pub enum TypedStoreValue {}

/// Marker of an [`OverseerStoreValue`] that is a `Slice`
pub enum SliceStoreValue {}

impl<T> sealed::StoreValueCodec<TypedStoreValue> for T
where
    T: OverseerValue + TryFrom<Slice, Error: Into<anyhow::Error>> + TryInto<Slice, Error: Into<anyhow::Error>>,
{
    fn stored_to_value(stored: &[u8]) -> Result<Value<'static>> {
        to_value(&T::try_from(Slice::from(stored)).map_err(Into::into)?)
    }

    fn value_to_stored(value: &Value<'_>) -> Result<Vec<u8>> {
        let stored: Slice = from_value::<T>(value)?.try_into().map_err(Into::into)?;
        Ok(stored.to_vec())
    }

    fn definition(types: &mut Types) -> DataType {
        T::definition(types)
    }
}

impl sealed::StoreValueCodec<SliceStoreValue> for Slice {
    fn stored_to_value(stored: &[u8]) -> Result<Value<'static>> {
        to_value(&bytes::Bytes::copy_from_slice(stored))
    }

    fn value_to_stored(value: &Value<'_>) -> Result<Vec<u8>> {
        Ok(from_value::<bytes::Bytes>(value)?.to_vec())
    }

    fn definition(types: &mut Types) -> DataType {
        <bytes::Bytes as specta::Type>::definition(types)
    }
}

/// Space Overseer can show, which is every space but a search space
pub trait OverseerSpace: sealed::SpaceHandle {}

impl<T: sealed::SpaceHandle> OverseerSpace for T {}

/// Encodes `value` the way its own `ToMessagePack` does, as a schema-less value.
pub(crate) fn to_value<T: ToMessagePack>(value: &T) -> Result<Value<'static>> {
    let bytes = zerompk::to_msgpack_vec(value)?;
    Ok(into_owned(zerompk::from_msgpack::<Value<'_>>(&bytes)?))
}

pub(crate) fn from_value<T: FromMessagePackOwned>(value: &Value<'_>) -> Result<T> {
    Ok(zerompk::from_msgpack(&zerompk::to_msgpack_vec(value)?)?)
}

fn into_owned(value: Value<'_>) -> Value<'static> {
    match value {
        Value::Nil => Value::Nil,
        Value::Boolean(value) => Value::Boolean(value),
        Value::Unsigned(value) => Value::Unsigned(value),
        Value::Signed(value) => Value::Signed(value),
        Value::Float32(value) => Value::Float32(value),
        Value::Float64(value) => Value::Float64(value),
        Value::String(value) => Value::String(value.into_owned().into()),
        Value::Binary(value) => Value::Binary(value.into_owned().into()),
        Value::Array(values) => Value::Array(values.into_iter().map(into_owned).collect()),
        Value::Map(entries) => Value::Map(entries.into_iter().map(|(key, value)| (into_owned(key), into_owned(value))).collect()),
        Value::Extension(tag, bytes) => Value::Extension(tag, bytes.into_owned().into()),
    }
}

/// A space's namespace and name, shown as `namespace/name`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SpaceId {
    pub(crate) namespace: String,
    pub(crate) name: String,
}

impl SpaceId {
    pub(crate) fn new(namespace: &str, name: &str) -> Result<Self> {
        let id = Self {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
        };
        id.validate()?;
        Ok(id)
    }

    /// Overseer's routes take the id as two path segments, so neither part may be empty or hold a `/`.
    pub(crate) fn validate(&self) -> Result<()> {
        for part in [&self.namespace, &self.name] {
            if part.is_empty() || part.contains('/') {
                return Err(anyhow!("Space id '{self}' needs a namespace and a name, neither empty nor holding a '/'"));
            }
        }
        Ok(())
    }
}

impl fmt::Display for SpaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.namespace, self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpaceKind {
    Rkyv,
    Store,
    Alias,
    Blob,
    HeldBlob {
        variants: Vec<String>,
    },
}

impl SpaceKind {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Rkyv => "rkyv",
            Self::Store => "store",
            Self::Alias => "alias",
            Self::Blob => "blob",
            Self::HeldBlob {
                ..
            } => "held_blob",
        }
    }

    pub(crate) fn is_alias(&self) -> bool {
        matches!(self, Self::Alias)
    }
}

/// One of a space's types: its identity, for matching alias targets, and its schema.
#[derive(Clone, Copy)]
pub(crate) struct TypeSlot {
    pub(crate) id: TypeId,
    pub(crate) name: &'static str,
    pub(crate) define: fn(&mut Types) -> DataType,
}

impl TypeSlot {
    pub(crate) fn of<T: specta::Type + 'static>() -> Self {
        Self {
            id: TypeId::of::<T>(),
            name: std::any::type_name::<T>(),
            define: T::definition,
        }
    }

    pub(crate) fn of_store_value<T: OverseerStoreValue<M>, M>() -> Self {
        Self {
            id: TypeId::of::<T>(),
            name: std::any::type_name::<T>(),
            define: T::definition,
        }
    }
}

/// The types a space stores, as its kind has them. An alias's value is a key of its target.
#[derive(Clone, Copy)]
pub(crate) struct SpaceTypes {
    pub(crate) key: TypeSlot,
    pub(crate) value: Option<TypeSlot>,
    pub(crate) holder: Option<TypeSlot>,
    pub(crate) reason: Option<TypeSlot>,
}

/// What a space tells the catalog when it opens.
#[derive(Clone)]
pub(crate) struct Registration {
    pub(crate) kind: SpaceKind,
    /// Every part the space owns, the one identifying it first
    pub(crate) parts: Vec<RawSpace>,
    /// The parts whose keys are the space's rows, without the id. A held blob row is in any of its variants', and
    /// every other kind has exactly one, which its edits write to.
    pub(crate) rows: Vec<RawSpace>,
    pub(crate) codec: Arc<dyn RowCodec>,
    /// How blob and held blob spaces open their blobs
    pub(crate) blobs: Option<Arc<dyn BlobSource>>,
    pub(crate) types: SpaceTypes,
}

/// Decides what to show for a download: the borrowed key's raw bytes, the variant (`None` in a plain
/// blob space) and the snapshot the manifest came from.
pub(crate) type BlobMetaFn = Arc<dyn Fn(&[u8], Option<Variant>, &Snapshot) -> Option<BlobMeta> + Send + Sync>;

/// How the app wants Overseer to treat one space, set with [`OverseerBuilder::policy`](super::OverseerBuilder::policy).
#[derive(Clone, Default)]
pub(crate) struct Policy {
    pub(crate) read_only: Option<String>,
    /// The primary part of the space an alias points into, when the app names it
    pub(crate) target: Option<RawSpace>,
    pub(crate) max_value_bytes: Option<usize>,
    pub(crate) blob_meta: Option<BlobMetaFn>,
}

#[derive(Clone)]
pub(crate) struct SpaceEntry {
    pub(crate) id: SpaceId,
    pub(crate) space: Registration,
    pub(crate) policy: Policy,
    /// The derivation that rebuilds the space, if it's derived
    pub(crate) derived_by: Option<String>,
}

impl SpaceEntry {
    /// Why the space can't be written, or `None` when it can be. Held blob spaces never can, since
    /// their blobs live exactly as long as the app's holds.
    pub(crate) fn read_only(&self) -> Option<&str> {
        match (&self.policy.read_only, &self.space.kind) {
            (Some(reason), _) => Some(reason),
            (
                None,
                SpaceKind::HeldBlob {
                    ..
                },
            ) => Some("held"),
            (None, _) => None,
        }
    }
}

/// A search space's parts, which Overseer lists in stats only, with no schema and no codec.
#[derive(Clone)]
pub(crate) struct HiddenEntry {
    pub(crate) owner: SpaceId,
    pub(crate) parts: Vec<RawSpace>,
}

/// Collects every space as it opens. Carried by the database initializer and moved into the
/// [`Database`](crate::Database) once it's built.
#[derive(Default)]
pub(crate) struct CatalogBuilder {
    spaces: Vec<SpaceEntry>,
    hidden: Vec<HiddenEntry>,
}

impl CatalogBuilder {
    /// Adds a space, read-only by default when `derived_by` names the derivation that rebuilds it, since an edit would
    /// be overwritten by the next rebuild or disagree with the data it's derived from
    pub(crate) fn register(&mut self, id: SpaceId, space: Registration, derived_by: Option<&str>) -> Result<()> {
        self.ensure_new(&id)?;
        self.spaces.push(SpaceEntry {
            id,
            space,
            policy: Policy {
                read_only: derived_by.map(|derivation| format!("rebuilt by {derivation}")),
                ..Policy::default()
            },
            derived_by: derived_by.map(str::to_owned),
        });
        Ok(())
    }

    pub(crate) fn register_hidden(&mut self, owner: SpaceId, parts: Vec<RawSpace>) -> Result<()> {
        self.ensure_new(&owner)?;
        self.hidden.push(HiddenEntry {
            owner,
            parts,
        });
        Ok(())
    }

    fn ensure_new(&self, id: &SpaceId) -> Result<()> {
        let taken = self.spaces.iter().any(|entry| entry.id == *id) || self.hidden.iter().any(|entry| entry.owner == *id);
        if taken {
            return Err(anyhow!("Two spaces are both registered as '{id}'"));
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Catalog {
        Catalog {
            spaces: self.spaces,
            hidden: self.hidden,
        }
    }
}

/// Every space of a database, as Overseer shows it.
#[derive(Clone)]
pub(crate) struct Catalog {
    pub(crate) spaces: Vec<SpaceEntry>,
    pub(crate) hidden: Vec<HiddenEntry>,
}

impl Catalog {
    /// The space whose primary part, the first it registered, is `primary_part` itself, staged by this database
    pub(crate) fn position(&self, primary_part: &RawSpace) -> Option<usize> {
        self.spaces.iter().position(|entry| entry.space.parts.first().is_some_and(|part| part.is(primary_part)))
    }

    /// The space addressed by `namespace/name` in a route.
    pub(crate) fn find(&self, namespace: &str, name: &str) -> Option<usize> {
        self.spaces.iter().position(|entry| entry.id.namespace == namespace && entry.id.name == name)
    }

    /// Every part of every space, search spaces included, with the space it belongs to
    pub(crate) fn parts(&self) -> impl Iterator<Item = (&SpaceId, &RawSpace)> {
        let spaces = self.spaces.iter().map(|entry| (&entry.id, &entry.space.parts));
        let hidden = self.hidden.iter().map(|entry| (&entry.owner, &entry.parts));
        spaces.chain(hidden).flat_map(|(id, parts)| parts.iter().map(move |part| (id, part)))
    }
}

/// Download metadata of a blob
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlobMeta {
    /// File name to save the blob as, or empty to leave it to the browser
    pub filename: String,
    /// MIME type of the blob
    pub content_type: String,
    /// If `true`, the blob may render in the browser
    ///
    /// Must be `false` for any upload that could be HTML or script.
    pub inline_safe: bool,
}

/// Overseer's policy for one space, set with [`OverseerBuilder::policy`](super::OverseerBuilder::policy)
///
/// A derived space starts read-only.
pub struct SpacePolicy<S> {
    pub(crate) policy: Policy,
    pub(crate) _space: PhantomData<fn(&S)>,
}

impl<S> SpacePolicy<S> {
    fn set(mut self, update: impl FnOnce(&mut Policy)) -> Self {
        update(&mut self.policy);
        self
    }

    /// Makes the space read-only, showing `reason`.
    pub fn read_only(self, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        self.set(|policy| policy.read_only = Some(reason))
    }

    /// Makes the space writable, a derived one included. A held blob space stays read-only.
    pub fn writable(self) -> Self {
        self.set(|policy| policy.read_only = None)
    }

    /// Sets the maximum value size shown in a page, overriding [`OverseerLimits`](super::OverseerLimits).
    pub fn max_value_bytes(self, bytes: usize) -> Self {
        self.set(|policy| policy.max_value_bytes = Some(bytes))
    }

    fn target(self, target: &impl OverseerSpace) -> Self {
        let primary = target.primary_part().clone();
        self.set(|policy| policy.target = Some(primary))
    }

    fn meta(self, meta: BlobMetaFn) -> Self {
        self.set(|policy| policy.blob_meta = Some(meta))
    }
}

impl<K, V> SpacePolicy<AliasSpace<K, V>> {
    /// Sets the space this alias's values are keys of, for when several spaces share that key type.
    pub fn targets(self, target: &impl OverseerSpace) -> Self {
        self.target(target)
    }
}

impl<K: KeySource<K>> SpacePolicy<LargeBlobSpace<K>> {
    /// Sets the download metadata of each blob, from its key, `None` and the snapshot it was read in.
    ///
    /// A blob with no metadata downloads as an `application/octet-stream` attachment.
    pub fn blob_meta<F>(self, meta: F) -> Self
    where
        F: for<'a> Fn(K::GetType<'a>, Option<Variant>, &Snapshot) -> Option<BlobMeta> + Send + Sync + 'static,
    {
        self.meta(Arc::new(move |raw, variant, snapshot| meta(K::try_decode(raw).ok()?, variant, snapshot)))
    }
}

impl<K: KeySource<K>, H, R> SpacePolicy<HeldBlobSpace<K, H, R>> {
    /// Sets the download metadata of each blob, from its key, its [`Variant`] and the snapshot it was read in.
    ///
    /// A blob with no metadata downloads as an `application/octet-stream` attachment.
    pub fn blob_meta<F>(self, meta: F) -> Self
    where
        F: for<'a> Fn(K::GetType<'a>, Option<Variant>, &Snapshot) -> Option<BlobMeta> + Send + Sync + 'static,
    {
        self.meta(Arc::new(move |raw, variant, snapshot| meta(K::try_decode(raw).ok()?, variant, snapshot)))
    }
}
