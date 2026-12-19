//! Read and write methods shared by every space of rows.

use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use fjall::{Guard, OptimisticTxDatabase, OptimisticTxKeyspace, OptimisticWriteTx, Slice};

use crate::database::SpaceGroup;
use crate::estimate::SpaceEstimate;
use crate::meta::{Location, SHARED_TREE};
use crate::placement::Placement;
#[cfg(any(feature = "search", feature = "overseer"))]
use crate::prefix::StoredBounds;
use crate::prefix::{RangeIter, clamped, remove_scanned, stored_prefix};
use crate::rkyv_space::TryToRkyvSlice;
use crate::space_type::{Declared, SpaceType};
use crate::{FjallResult, KeyPrefix, KeyRange, KeySource, Readable, ReturnType, SpaceKey, ToKeySlice};

pub(crate) mod sealed {
    pub trait Sealed {}
}

/// The longest key a tree holds, lsm-tree's limit, which counts what a space puts before its keys
pub(crate) const MAX_STORED_KEY: usize = u16::MAX as usize;

/// Whether a tree can hold the key stored as `stored`: lsm-tree holds keys of 1 to 65,535 bytes. Nothing can be stored
/// under any other, so a read of one finds nothing.
pub(crate) fn storable(stored: &[u8]) -> bool {
    (1..=MAX_STORED_KEY).contains(&stored.len())
}

/// Fails unless `tree` can hold the key stored as `stored`, which a write checks rather than let lsm-tree panic
pub(crate) fn ensure_storable(stored: &[u8], tree: &str) -> Result<()> {
    match storable(stored) {
        true => Ok(()),
        false => Err(unstorable(stored, tree)),
    }
}

/// Why `tree` can't hold the key stored as `stored`
fn unstorable(stored: &[u8], tree: &str) -> anyhow::Error {
    match stored.len() {
        0 => anyhow::anyhow!(
            "`{tree}` can't hold a key that encodes to nothing, like an empty string or `()`. Only a space in `shared` \
             can, since its id comes before every key there."
        ),
        len => anyhow::anyhow!(
            "`{tree}` can't hold a key stored as {len} bytes, past the {MAX_STORED_KEY} a key can be with the space's id \
             and its part's own bytes before it"
        ),
    }
}

/// Where a space's rows live: the tree, and in `shared` the id the space stores before every key there. Every part of
/// a composite space is one too. The byte-level methods take and give keys without the id, all but
/// [`scan`](Self::scan)'s guards, which hold whole stored keys for [`body`](Self::body) to strip.
///
/// Staging only works out where the rows will live, and the tree's handle is bound once every check has passed, so a
/// space can't be read or written while it's staged.
#[doc(hidden)]
#[derive(Clone)]
pub struct RawSpace {
    pub(crate) database: OptimisticTxDatabase,
    keyspace: Arc<OnceLock<OptimisticTxKeyspace>>,
    #[cfg(feature = "overseer")]
    name: Arc<str>,
    tree: Arc<str>,
    id: [u8; 2],
    shared: bool,
    /// Whether it stands for a space the store doesn't have, which a migration reads as empty
    absent: bool,
}

impl RawSpace {
    /// The space at `location`, whose tree [`bind`](Self::bind) hands it later
    pub(crate) fn new(database: OptimisticTxDatabase, name: &str, location: &Location) -> Self {
        #[cfg(not(feature = "overseer"))]
        let _ = name;
        Self {
            database,
            keyspace: Arc::default(),
            #[cfg(feature = "overseer")]
            name: name.into(),
            tree: location.tree.as_str().into(),
            id: location.prefix(),
            shared: location.tree == SHARED_TREE,
            absent: false,
        }
    }

    /// A space the store has no entry for, which reads as empty and is never written
    pub(crate) fn absent(database: &OptimisticTxDatabase) -> Self {
        Self {
            database: database.clone(),
            keyspace: Arc::default(),
            #[cfg(feature = "overseer")]
            name: "".into(),
            tree: "".into(),
            id: [0; 2],
            shared: false,
            absent: true,
        }
    }

    pub(crate) fn is_absent(&self) -> bool {
        self.absent
    }

    /// The tree's handle for a read, or `None` for an absent space, which reads as empty
    fn readable(&self) -> Option<&OptimisticTxKeyspace> {
        (!self.absent).then(|| self.keyspace())
    }

    /// Hands every clone of the space the handle of its tree
    pub(crate) fn bind(&self, keyspace: OptimisticTxKeyspace) {
        // A space is only ever bound once
        let _ = self.keyspace.set(keyspace);
    }

    pub(crate) fn keyspace(&self) -> &OptimisticTxKeyspace {
        self.keyspace.get().expect("a space can't be read or written until its database has opened")
    }

    /// Whether `other` is this very part, staged by the same open of the same database. Another store's part can live
    /// at the same tree and id, so only this tells them apart.
    #[cfg(feature = "overseer")]
    pub(crate) fn is(&self, other: &RawSpace) -> bool {
        Arc::ptr_eq(&self.keyspace, &other.keyspace)
    }

    /// Claims `name` in `group` and opens the space of type `S` there
    pub(crate) fn open<S: SpaceType>(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        let full_name = group.claim(name)?;
        group.open_space(&full_name, placement, &Declared::of::<S>())
    }

    /// The full name of the space, or of the part, which Overseer shows
    #[cfg(feature = "overseer")]
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The name of the tree the rows are in
    pub(crate) fn tree(&self) -> &str {
        &self.tree
    }

    /// The space's id, which every key of it starts with in `shared`
    pub(crate) fn id(&self) -> u16 {
        u16::from_be_bytes(self.id)
    }

    /// What the space stores before every key: its id in `shared`, and nothing in a tree of its own
    pub(crate) fn scope(&self) -> &[u8] {
        match self.shared {
            true => &self.id,
            false => &[],
        }
    }

    /// `body` as stored
    pub(crate) fn stored(&self, body: &[u8]) -> Vec<u8> {
        [self.scope(), body].concat()
    }

    /// A stored key without the scope
    pub(crate) fn body<'a>(&self, stored: &'a [u8]) -> &'a [u8] {
        &stored[self.scope().len().min(stored.len())..]
    }

    pub(crate) fn get(&self, tx: &impl Readable, body: &[u8]) -> fjall::Result<Option<Slice>> {
        let stored = self.stored(body);
        match storable(&stored) {
            true => tx.get(self.keyspace(), stored),
            false => Ok(None),
        }
    }

    pub(crate) fn contains(&self, tx: &impl Readable, body: &[u8]) -> fjall::Result<bool> {
        let stored = self.stored(body);
        Ok(storable(&stored) && tx.contains_key(self.keyspace(), stored)?)
    }

    pub(crate) fn insert(&self, tx: &mut OptimisticWriteTx, body: &[u8], value: impl Into<Slice>) -> Result<()> {
        let stored = self.stored(body);
        ensure_storable(&stored, &self.tree)?;
        tx.insert(self.keyspace(), stored, value);
        Ok(())
    }

    /// Removes the row under `body`, of which there's none when the tree can't hold its key
    pub(crate) fn remove(&self, tx: &mut OptimisticWriteTx, body: &[u8]) {
        let stored = self.stored(body);
        if storable(&stored) {
            tx.remove(self.keyspace(), stored);
        }
    }

    #[cfg(feature = "search")]
    pub(crate) fn take(&self, tx: &mut OptimisticWriteTx, body: &[u8]) -> fjall::Result<Option<Slice>> {
        let stored = self.stored(body);
        match storable(&stored) {
            true => tx.take(self.keyspace(), stored),
            false => Ok(None),
        }
    }

    /// Every row whose body starts with `prefix`, none when it's longer than any key
    pub(crate) fn scan(&self, tx: &impl Readable, prefix: &[u8]) -> RangeIter {
        let stored = self.stored(prefix);
        (stored.len() <= MAX_STORED_KEY)
            .then(|| tx.prefix(&self.database, self.keyspace(), stored))
            .into_iter()
            .flatten()
    }

    /// Every row whose body is in `bounds`, reading nothing for bounds that can't hold one
    #[cfg(any(feature = "search", feature = "overseer"))]
    pub(crate) fn scan_bounds(&self, tx: &impl Readable, bounds: StoredBounds) -> RangeIter {
        let bounds = self.stored_bounds(bounds).and_then(clamped);
        bounds.map(|bounds| tx.range(&self.database, self.keyspace(), bounds)).into_iter().flatten()
    }

    /// Bounds over bodies as bounds over stored keys, or `None` when they can't hold one
    #[cfg(any(feature = "search", feature = "overseer"))]
    fn stored_bounds(&self, (start, end): StoredBounds) -> Option<StoredBounds> {
        use std::ops::Bound;

        use crate::prefix::successor;

        let start = match start {
            Bound::Unbounded => Bound::Included(self.scope().to_vec()),
            bound => bound.map(|body| self.stored(&body)),
        };
        let end = match end {
            Bound::Unbounded => successor(self.scope().to_vec()).map_or(Bound::Unbounded, Bound::Excluded),
            bound => bound.map(|body| self.stored(&body)),
        };
        crate::prefix::holds_any(&start, &end).then_some((start, end))
    }

    fn key<K: KeySource<K>>(&self, key: impl ToKeySlice<K>) -> Slice {
        key.to_stored(self.scope())
    }

    /// `key` as stored, failing when the tree can't hold it
    fn writable<K: KeySource<K>>(&self, key: impl ToKeySlice<K>) -> Result<Slice> {
        let stored = self.key(key);
        ensure_storable(&stored, &self.tree)?;
        Ok(stored)
    }

    /// `key` as stored, or `None` when the tree can't hold it, so nothing is stored under it
    pub(crate) fn readable_key<K: KeySource<K>>(&self, key: impl ToKeySlice<K>) -> Option<(&OptimisticTxKeyspace, Slice)> {
        let stored = self.key(key);
        storable(&stored).then_some(stored).zip(self.readable()).map(|(stored, keyspace)| (keyspace, stored))
    }

    fn prefixed<K>(&self, tx: &impl Readable, prefix: impl KeyPrefix<K>) -> RangeIter {
        let prefix = stored_prefix(self.scope(), prefix);
        let readable = self.readable().filter(|_| prefix.len() <= MAX_STORED_KEY);
        readable.map(|keyspace| tx.prefix(&self.database, keyspace, prefix)).into_iter().flatten()
    }

    fn range<K>(&self, tx: &impl Readable, range: impl Into<KeyRange<K>>) -> RangeIter {
        let bounds = range.into().stored_bounds(self.scope()).and_then(clamped).zip(self.readable());
        bounds.map(|(bounds, keyspace)| tx.range(&self.database, keyspace, bounds)).into_iter().flatten()
    }
}

#[cfg(feature = "overseer")]
impl<S: ReadSpace> crate::overseer::SpaceHandle for S {
    fn primary_part(&self) -> &RawSpace {
        self.raw()
    }
}

/// Codec of a [`StoreSpace`](crate::StoreSpace), converting `V` values to and from `Slice`
pub struct StoreCodec<V>(PhantomData<fn() -> V>);

/// Codec of an [`RkyvSpace`](crate::RkyvSpace), archiving `V` values with rkyv
pub struct RkyvCodec<V>(PhantomData<fn() -> V>);

/// Codec of an [`AliasSpace`](crate::AliasSpace), storing `V` keys of another space
pub struct AliasCodec<V>(PhantomData<fn() -> V>);

/// Value a space with the codec `C` can store
///
/// - [`StoreCodec`] takes anything `Into` its value type.
/// - [`RkyvCodec`] takes the value, a reference to it or its archived bytes, through [`TryToRkyvSlice`].
/// - [`AliasCodec`] takes any key of the space it points into.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a value this space can store",
    label = "the space stores its values through `{C}`",
    note = "a store space takes anything `Into` its value type, an rkyv space the value, a reference to it or its archive, and an alias space a key of the space it points into"
)]
pub trait IntoStored<C> {
    /// The value's stored bytes
    #[doc(hidden)]
    fn into_stored(self) -> Result<Slice>;
}

impl<V, T: Into<V>> IntoStored<StoreCodec<V>> for T
where
    V: TryInto<Slice, Error: Into<anyhow::Error>>,
{
    fn into_stored(self) -> Result<Slice> {
        self.into().try_into().map_err(Into::into)
    }
}

impl<V, T: TryToRkyvSlice<V>> IntoStored<RkyvCodec<V>> for T {
    fn into_stored(self) -> Result<Slice> {
        self.try_to_slice()
    }
}

impl<V: KeySource<V>, T: ToKeySlice<V>> IntoStored<AliasCodec<V>> for T {
    fn into_stored(self) -> Result<Slice> {
        Ok(self.to_slice())
    }
}

/// Read methods of a space of rows
///
/// `iter*` scans every row, `iter*_prefixed` the rows under a [`KeyPrefix`] and `range*` the rows in a [`KeyRange`].
/// The bare scans yield keys and values, `_keys` keys, `_values` values and `_guarded` unread rows. Every scan is
/// double-ended.
pub trait ReadSpace: sealed::Sealed + Sized {
    /// Key type, read back as [`SpaceKey`](struct@crate::SpaceKey)s
    type Key: KeySource<Self::Key>;
    /// Value type as read
    type Value;
    /// Value type as an update closure receives it, borrowing the stored bytes where possible
    type ValueRef<'a>;
    /// Codec of the values, which decides what [`IntoStored`] takes
    type Codec;

    #[doc(hidden)]
    fn raw(&self) -> &RawSpace;

    #[doc(hidden)]
    fn decode_value(stored: Slice) -> Result<Self::Value>;

    #[doc(hidden)]
    fn decode_ref(stored: &Slice) -> Result<Self::ValueRef<'_>>;

    /// Retrieves the value under `key`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use kerros::prelude::*;
    /// # use kerros::{Database, DatabaseConfig, NoTx, RkyvSpace, Schema, SpaceGroup};
    /// #
    /// # #[derive(SpaceGroup)]
    /// # struct ContactSpaces {
    /// #     names: RkyvSpace<u32, String>,
    /// # }
    /// #
    /// # #[derive(Schema)]
    /// # struct Spaces {
    /// #     contacts: ContactSpaces,
    /// # }
    /// #
    /// # let folder = tempfile::tempdir()?;
    /// # let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
    /// let names = &database.contacts.names;
    /// let mut tx = database.write_tx()?;
    /// names.insert(&mut tx, 1, &"Ada".to_owned())?;
    /// tx.commit()??;
    ///
    /// let name = names.get(&NoTx, 1)?;
    /// assert_eq!(name.unwrap().as_str(), "Ada");
    /// #
    /// # Ok::<_, anyhow::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't decode.
    fn get(&self, tx: &impl Readable, key: impl ToKeySlice<Self::Key>) -> Result<Option<Self::Value>> {
        let Some((keyspace, key)) = self.raw().readable_key(key) else {
            return Ok(None);
        };
        tx.get(keyspace, key)?.map(Self::decode_value).transpose()
    }

    /// Returns `true` if the space contains `key`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    fn contains_key(&self, tx: &impl Readable, key: impl ToKeySlice<Self::Key>) -> FjallResult<bool> {
        self.raw().readable_key(key).map_or(Ok(false), |(keyspace, key)| tx.contains_key(keyspace, key))
    }

    /// Retrieves the size of the value under `key`, without reading it.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    fn size_of(&self, tx: &impl Readable, key: impl ToKeySlice<Self::Key>) -> FjallResult<Option<u32>> {
        let raw = self.raw();
        raw.readable_key(key).map_or(Ok(None), |(keyspace, key)| tx.size_of(&raw.database, keyspace, key))
    }

    /// Scans the entire space, returning the number of rows.
    ///
    /// ###### Caution
    ///
    /// This operation scans the entire space: O(n) complexity!
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    fn len(&self, tx: &impl Readable) -> FjallResult<usize> {
        self.raw().prefixed::<Self::Key>(tx, ()).try_fold(0, |count, guard| guard.key().map(|_| count + 1))
    }

    /// Returns `true` if the space is empty.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    fn is_empty(&self, tx: &impl Readable) -> FjallResult<bool> {
        Ok(!self.contains_prefixed(tx, ())?)
    }

    /// Returns the first row, the one with the minimum key.
    fn first_key_value(&self, tx: &impl Readable) -> Option<DataGuard<Self>> {
        self.iter_guarded(tx).next()
    }

    /// Returns the last row, the one with the maximum key.
    fn last_key_value(&self, tx: &impl Readable) -> Option<DataGuard<Self>> {
        self.iter_guarded(tx).next_back()
    }

    /// Returns an iterator that scans through the entire space.
    fn iter(&self, tx: &impl Readable) -> Pairs<Self> {
        self.iter_prefixed(tx, ())
    }

    /// Returns an iterator over every row, unread.
    fn iter_guarded(&self, tx: &impl Readable) -> Guarded<Self> {
        self.iter_guarded_prefixed(tx, ())
    }

    /// Returns an iterator over every key.
    fn iter_keys(&self, tx: &impl Readable) -> Keys<Self> {
        self.iter_keys_prefixed(tx, ())
    }

    /// Returns an iterator over every value.
    fn iter_values(&self, tx: &impl Readable) -> Values<Self> {
        self.iter_values_prefixed(tx, ())
    }

    /// Returns an iterator over the rows under `prefix`.
    fn iter_prefixed(&self, tx: &impl Readable, prefix: impl KeyPrefix<Self::Key>) -> Pairs<Self> {
        Pairs::new(self.raw(), self.raw().prefixed(tx, prefix))
    }

    /// Returns an iterator over the rows under `prefix`, unread.
    fn iter_guarded_prefixed(&self, tx: &impl Readable, prefix: impl KeyPrefix<Self::Key>) -> Guarded<Self> {
        Guarded::new(self.raw(), self.raw().prefixed(tx, prefix))
    }

    /// Returns an iterator over the keys under `prefix`.
    fn iter_keys_prefixed(&self, tx: &impl Readable, prefix: impl KeyPrefix<Self::Key>) -> Keys<Self> {
        Keys::new(self.raw(), self.raw().prefixed(tx, prefix))
    }

    /// Returns an iterator over the values under `prefix`.
    fn iter_values_prefixed(&self, tx: &impl Readable, prefix: impl KeyPrefix<Self::Key>) -> Values<Self> {
        Values::new(self.raw(), self.raw().prefixed(tx, prefix))
    }

    /// Returns an iterator over the rows in `range`.
    fn range(&self, tx: &impl Readable, range: impl Into<KeyRange<Self::Key>>) -> Pairs<Self> {
        Pairs::new(self.raw(), self.raw().range(tx, range))
    }

    /// Returns an iterator over the rows in `range`, unread.
    fn range_guarded(&self, tx: &impl Readable, range: impl Into<KeyRange<Self::Key>>) -> Guarded<Self> {
        Guarded::new(self.raw(), self.raw().range(tx, range))
    }

    /// Returns an iterator over the keys in `range`.
    fn range_keys(&self, tx: &impl Readable, range: impl Into<KeyRange<Self::Key>>) -> Keys<Self> {
        Keys::new(self.raw(), self.raw().range(tx, range))
    }

    /// Returns an iterator over the values in `range`.
    fn range_values(&self, tx: &impl Readable, range: impl Into<KeyRange<Self::Key>>) -> Values<Self> {
        Values::new(self.raw(), self.raw().range(tx, range))
    }

    /// Returns the first row under `prefix`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't decode.
    fn first_prefixed(&self, tx: &impl Readable, prefix: impl KeyPrefix<Self::Key>) -> Result<Option<Row<Self>>> {
        self.iter_prefixed(tx, prefix).next().transpose()
    }

    /// Returns `true` if any key is under `prefix`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    fn contains_prefixed(&self, tx: &impl Readable, prefix: impl KeyPrefix<Self::Key>) -> FjallResult<bool> {
        Ok(self.raw().prefixed(tx, prefix).next().map(Guard::key).transpose()?.is_some())
    }

    /// Returns the estimated rows and bytes of the space, or `None` with no estimate.
    ///
    /// A space in the shared keyspace probes at most a few hundred rows per table it shares.
    fn estimate(&self) -> Option<SpaceEstimate> {
        self.raw().estimate()
    }
}

/// Write methods of a space of rows
///
/// An update closure receives the value as a [`ValueRef`](ReadSpace::ValueRef) and returns anything [`IntoStored`],
/// or `None` to remove the row. A closure that fails leaves the row as it was. A key can't be stored if it is over
/// 65,535 bytes with the space's id, or empty in a dedicated keyspace.
pub trait WriteSpace: ReadSpace {
    #[doc(hidden)]
    fn encode_value(&self, value: impl IntoStored<Self::Codec>) -> Result<Slice> {
        value.into_stored()
    }

    /// Inserts a row, replacing the value under `key` if any.
    ///
    /// # Examples
    ///
    /// ```
    /// # use kerros::prelude::*;
    /// # use kerros::{Database, DatabaseConfig, NoTx, RkyvSpace, Schema, SpaceGroup};
    /// #
    /// # #[derive(SpaceGroup)]
    /// # struct ContactSpaces {
    /// #     names: RkyvSpace<u32, String>,
    /// # }
    /// #
    /// # #[derive(Schema)]
    /// # struct Spaces {
    /// #     contacts: ContactSpaces,
    /// # }
    /// #
    /// # let folder = tempfile::tempdir()?;
    /// # let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
    /// let names = &database.contacts.names;
    /// let mut tx = database.write_tx()?;
    /// names.insert(&mut tx, 1, &"Ada".to_owned())?;
    /// tx.commit()??;
    ///
    /// assert!(names.contains_key(&NoTx, 1)?);
    /// #
    /// # Ok::<_, anyhow::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Will return `Err` if the value doesn't encode, or if the key can't be stored.
    fn insert(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        value: impl IntoStored<Self::Codec>,
    ) -> Result<()> {
        let value = self.encode_value(value)?;
        let raw = self.raw();
        tx.insert(raw.keyspace(), raw.writable(key)?, value);
        Ok(())
    }

    /// Removes the row under `key`.
    fn remove(&self, tx: &mut OptimisticWriteTx, key: impl ToKeySlice<Self::Key>) {
        if let Some((keyspace, key)) = self.raw().readable_key(key) {
            tx.remove(keyspace, key);
        }
    }

    /// Removes every row under `prefix`, returning the number removed.
    ///
    /// The rows are read through `tx`, and the removal conflicts with a concurrent write under `prefix`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    fn remove_prefixed(&self, tx: &mut OptimisticWriteTx, prefix: impl KeyPrefix<Self::Key>) -> FjallResult<usize> {
        let raw = self.raw();
        let scan = raw.prefixed(&*tx, prefix);
        remove_scanned(tx, raw.keyspace(), scan)
    }

    /// Removes the row under `key`, returning its value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't decode.
    fn take(&self, tx: &mut OptimisticWriteTx, key: impl ToKeySlice<Self::Key>) -> Result<Option<Self::Value>> {
        let Some((keyspace, key)) = self.raw().readable_key(key) else {
            return Ok(None);
        };
        tx.take(keyspace, key)?.map(Self::decode_value).transpose()
    }

    /// Replaces the value under `key` with `value`, or removes the row on `None`, returning the value `return_type`
    /// names. A missing row stays missing.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if a value doesn't encode or decode.
    fn update(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        value: Option<impl IntoStored<Self::Codec>>,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>> {
        let value = value.map(|value| self.encode_value(value)).transpose()?;
        update_raw(self, tx, key, return_type, |old| Ok(old.and(value)))
    }

    /// Replaces the value under `key` with what `update` returns, returning the value `return_type` names. A missing
    /// row stays missing.
    ///
    /// # Examples
    ///
    /// ```
    /// # use kerros::prelude::*;
    /// # use kerros::{Database, DatabaseConfig, NoTx, ReturnType, RkyvSpace, Schema, SpaceGroup};
    /// #
    /// # #[derive(SpaceGroup)]
    /// # struct ContactSpaces {
    /// #     names: RkyvSpace<u32, String>,
    /// # }
    /// #
    /// # #[derive(Schema)]
    /// # struct Spaces {
    /// #     contacts: ContactSpaces,
    /// # }
    /// #
    /// # let folder = tempfile::tempdir()?;
    /// # let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
    /// let names = &database.contacts.names;
    /// let mut tx = database.write_tx()?;
    /// names.insert(&mut tx, 1, &"ada".to_owned())?;
    /// names.update_with(&mut tx, 1, |name| Some(name.to_uppercase()), ReturnType::NewValue)?;
    /// tx.commit()??;
    ///
    /// assert_eq!(names.get(&NoTx, 1)?.unwrap().as_str(), "ADA");
    /// #
    /// # Ok::<_, anyhow::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if a value doesn't encode or decode.
    fn update_with<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        update: F,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Self::ValueRef<'a>) -> Option<R>,
    {
        update_value(self, tx, key, return_type, |old| Ok(old.and_then(update)))
    }

    /// Replaces the value under `key` like [`update_with`](Self::update_with), with an `update` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, or if `update` fails.
    fn try_update_with<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        update: F,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Self::ValueRef<'a>) -> Result<Option<R>>,
    {
        update_value(self, tx, key, return_type, |old| match old {
            Some(old) => update(old),
            None => Ok(None),
        })
    }

    /// Replaces the value under `key` with what `update` returns, or inserts `value` if the row is missing.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, or if an inserted key can't be
    /// stored.
    fn update_or_insert<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        update: F,
        value: Option<impl IntoStored<Self::Codec>>,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Self::ValueRef<'a>) -> Option<R>,
    {
        let value = value.map(|value| self.encode_value(value)).transpose()?;
        update_raw(self, tx, key, return_type, |old| match old {
            Some(old) => update(Self::decode_ref(old)?).map(|new| self.encode_value(new)).transpose(),
            None => Ok(value),
        })
    }

    /// Replaces the value under `key` with what `update` returns, or inserts what `insert` returns for a missing row.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, or if an inserted key can't be
    /// stored.
    fn update_or_insert_with<R1, R2, F1, F2>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        update: F1,
        insert: F2,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>>
    where
        R1: IntoStored<Self::Codec>,
        R2: IntoStored<Self::Codec>,
        F1: for<'a> FnOnce(Self::ValueRef<'a>) -> Option<R1>,
        F2: FnOnce() -> Option<R2>,
    {
        update_raw(self, tx, key, return_type, |old| match old {
            Some(old) => update(Self::decode_ref(old)?).map(|new| self.encode_value(new)).transpose(),
            None => insert().map(|new| self.encode_value(new)).transpose(),
        })
    }

    /// Updates or inserts like [`update_or_insert`](Self::update_or_insert), with an `update` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, if an inserted key can't be stored,
    /// or if `update` fails.
    fn try_update_or_insert<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        update: F,
        value: Option<impl IntoStored<Self::Codec>>,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Self::ValueRef<'a>) -> Result<Option<R>>,
    {
        let value = value.map(|value| self.encode_value(value)).transpose()?;
        update_raw(self, tx, key, return_type, |old| match old {
            Some(old) => update(Self::decode_ref(old)?)?.map(|new| self.encode_value(new)).transpose(),
            None => Ok(value),
        })
    }

    /// Updates or inserts like [`update_or_insert_with`](Self::update_or_insert_with), with closures that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, if an inserted key can't be stored,
    /// or if a closure fails.
    fn try_update_or_insert_with<R1, R2, F1, F2>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        update: F1,
        insert: F2,
        return_type: ReturnType,
    ) -> Result<Option<Self::Value>>
    where
        R1: IntoStored<Self::Codec>,
        R2: IntoStored<Self::Codec>,
        F1: for<'a> FnOnce(Self::ValueRef<'a>) -> Result<Option<R1>>,
        F2: FnOnce() -> Result<Option<R2>>,
    {
        update_raw(self, tx, key, return_type, |old| match old {
            Some(old) => update(Self::decode_ref(old)?)?.map(|new| self.encode_value(new)).transpose(),
            None => insert()?.map(|new| self.encode_value(new)).transpose(),
        })
    }

    /// Stores what `f` returns for the value under `key`, or for `None` if the row is missing, returning the new value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, or if an inserted key can't be
    /// stored.
    fn update_fetch<R, F>(&self, tx: &mut OptimisticWriteTx, key: impl ToKeySlice<Self::Key>, f: F) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Option<Self::ValueRef<'a>>) -> Option<R>,
    {
        update_value(self, tx, key, ReturnType::NewValue, |old| Ok(f(old)))
    }

    /// Stores what `f` returns for the value under `key`, or for `None` if the row is missing, returning the old value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, or if an inserted key can't be
    /// stored.
    fn fetch_update<R, F>(&self, tx: &mut OptimisticWriteTx, key: impl ToKeySlice<Self::Key>, f: F) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Option<Self::ValueRef<'a>>) -> Option<R>,
    {
        update_value(self, tx, key, ReturnType::OldValue, |old| Ok(f(old)))
    }

    /// Updates like [`update_fetch`](Self::update_fetch), with an `f` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, if an inserted key can't be stored,
    /// or if `f` fails.
    fn try_update_fetch<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        f: F,
    ) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Option<Self::ValueRef<'a>>) -> Result<Option<R>>,
    {
        update_value(self, tx, key, ReturnType::NewValue, f)
    }

    /// Updates like [`fetch_update`](Self::fetch_update), with an `f` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode or decode, if an inserted key can't be stored,
    /// or if `f` fails.
    fn try_fetch_update<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        key: impl ToKeySlice<Self::Key>,
        f: F,
    ) -> Result<Option<Self::Value>>
    where
        R: IntoStored<Self::Codec>,
        F: for<'a> FnOnce(Option<Self::ValueRef<'a>>) -> Result<Option<R>>,
    {
        update_value(self, tx, key, ReturnType::OldValue, f)
    }
}

/// Stores what `f` makes of the stored value under `key`, or of `None` when there's none, removing the row on `None`.
/// An error from `f` leaves the row as it was.
fn update_raw<S: WriteSpace>(
    space: &S,
    tx: &mut OptimisticWriteTx,
    key: impl ToKeySlice<S::Key>,
    return_type: ReturnType,
    f: impl FnOnce(Option<&Slice>) -> Result<Option<Slice>>,
) -> Result<Option<S::Value>> {
    let raw = space.raw();
    let key = raw.key(key);
    // Nothing is stored under a key the tree can't hold, and nothing can be
    if !storable(&key) {
        return match f(None)? {
            Some(_) => Err(unstorable(&key, raw.tree())),
            None => Ok(None),
        };
    }
    let mut error = None;
    let update = |old: Option<&Slice>| {
        f(old).unwrap_or_else(|failed| {
            error = Some(failed);
            old.cloned()
        })
    };
    let returned = match return_type {
        ReturnType::NewValue => tx.update_fetch(raw.keyspace(), key, update)?,
        ReturnType::OldValue => tx.fetch_update(raw.keyspace(), key, update)?,
    };
    if let Some(error) = error {
        return Err(error);
    }
    returned.map(S::decode_value).transpose()
}

/// [`update_raw`] with `f` given the value as the space hands it to update closures
fn update_value<S: WriteSpace, R: IntoStored<S::Codec>>(
    space: &S,
    tx: &mut OptimisticWriteTx,
    key: impl ToKeySlice<S::Key>,
    return_type: ReturnType,
    f: impl for<'a> FnOnce(Option<S::ValueRef<'a>>) -> Result<Option<R>>,
) -> Result<Option<S::Value>> {
    update_raw(space, tx, key, return_type, |old| {
        f(old.map(S::decode_ref).transpose()?)?.map(|new| space.encode_value(new)).transpose()
    })
}

/// Key and value of a row
pub type Row<S> = (SpaceKey<<S as ReadSpace>::Key>, <S as ReadSpace>::Value);

/// Row of a scan, read only as far as a method asks
pub struct DataGuard<S> {
    inner: Guard,
    /// Where the key's body starts in the stored key
    start: usize,
    _space: PhantomData<fn() -> S>,
}

impl<S: ReadSpace> DataGuard<S> {
    /// Reads the key.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn key(self) -> FjallResult<SpaceKey<S::Key>> {
        Ok(SpaceKey::stored(self.inner.key()?, self.start))
    }

    /// Reads the value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't decode.
    pub fn value(self) -> Result<S::Value> {
        S::decode_value(self.inner.value()?)
    }

    /// Reads the key and value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't decode.
    pub fn into_inner(self) -> Result<Row<S>> {
        let (key, value) = self.inner.into_inner()?;
        Ok((SpaceKey::stored(key, self.start), S::decode_value(value)?))
    }
}

/// The scans [`ReadSpace`] hands out. Each reads its rows in key order, or from the end with `.rev()`.
macro_rules! scans {
    ($($(#[$doc:meta])* $scan:ident: |$guard:ident, $start:ident| -> $item:ty $read:block)+) => {$(
        $(#[$doc])*
        pub struct $scan<S> {
            rows: RangeIter,
            /// Where each key's body starts in the stored key
            start: usize,
            _space: PhantomData<fn() -> S>,
        }

        impl<S: ReadSpace> $scan<S> {
            fn new(raw: &RawSpace, rows: RangeIter) -> Self {
                Self {
                    rows,
                    start: raw.scope().len(),
                    _space: PhantomData,
                }
            }

            #[allow(unused_variables, reason = "only the scans that hand out keys need the start")]
            fn read($guard: Guard, $start: usize) -> $item $read
        }

        impl<S: ReadSpace> Iterator for $scan<S> {
            type Item = $item;

            fn next(&mut self) -> Option<Self::Item> {
                self.rows.next().map(|guard| Self::read(guard, self.start))
            }
        }

        impl<S: ReadSpace> DoubleEndedIterator for $scan<S> {
            fn next_back(&mut self) -> Option<Self::Item> {
                self.rows.next_back().map(|guard| Self::read(guard, self.start))
            }
        }
    )+};
}

scans! {
    /// Scan over the keys and values of rows
    Pairs: |guard, start| -> Result<Row<S>> {
        let (key, value) = guard.into_inner()?;
        Ok((SpaceKey::stored(key, start), S::decode_value(value)?))
    }

    /// Scan over the keys of rows
    Keys: |guard, start| -> Result<SpaceKey<S::Key>> {
        Ok(SpaceKey::stored(guard.key()?, start))
    }

    /// Scan over the values of rows
    Values: |guard, start| -> Result<S::Value> {
        S::decode_value(guard.value()?)
    }

    /// Scan over unread rows
    Guarded: |guard, start| -> DataGuard<S> {
        DataGuard {
            inner: guard,
            start,
            _space: PhantomData,
        }
    }
}
