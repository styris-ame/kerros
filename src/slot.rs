//! Spaces of one value, or of none, read and written without a key.

use anyhow::Result;
use derive_where::derive_where;
use easy_rkyv::{TrustedRkyv, TrustedRkyvImpl, TrustedRkyvRef};
use fjall::{OptimisticWriteTx, Slice};
use migrateable::HashedTypeDef;

use crate::database::{SpaceGroup, StageSpace};
use crate::migration::BuildSpace;
use crate::placement::Placement;
use crate::space::{RawSpace, ReadSpace, RkyvCodec, WriteSpace, sealed};
use crate::space_type::{SpaceKind, SpaceType};
use crate::{FjallResult, OverseerValue, Readable, ReturnType, RkyvSpace, RkyvValue, TryToRkyvSlice};

/// Space of at most one rkyv-archived `V`
///
/// Hashes as an [`RkyvSpace<(), V>`](RkyvSpace), and either type opens a space stored as the other. The value is stored
/// under the empty key, which only [`Placement::Shared`] holds.
///
/// # Examples
///
/// ```
/// use kerros::{Database, DatabaseConfig, NoTx, Schema, Slot, SpaceGroup};
///
/// #[derive(SpaceGroup)]
/// struct SettingsSpaces {
///     theme: Slot<String>,
/// }
///
/// #[derive(Schema)]
/// struct Spaces {
///     settings: SettingsSpaces,
/// }
///
/// # let folder = tempfile::tempdir()?;
/// let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
///
/// let mut tx = database.write_tx()?;
/// database.settings.theme.set(&mut tx, &"dark".to_owned())?;
/// tx.commit()??;
///
/// assert_eq!(database.settings.theme.read(&NoTx)?.as_deref(), Some("dark"));
/// #
/// # Ok::<_, anyhow::Error>(())
/// ```
#[derive_where(Clone)]
pub struct Slot<V>(RkyvSpace<(), V>);

/// Space that is set or not
///
/// Hashes as an [`RkyvSpace<(), ()>`](RkyvSpace), and either type opens a space stored as the other. Like a [`Slot`],
/// it's stored under the empty key, which only [`Placement::Shared`] holds.
///
/// # Examples
///
/// ```
/// use kerros::{Database, DatabaseConfig, Flag, NoTx, Schema, SpaceGroup};
///
/// #[derive(SpaceGroup)]
/// struct AppSpaces {
///     seeded: Flag,
/// }
///
/// #[derive(Schema)]
/// struct Spaces {
///     app: AppSpaces,
/// }
///
/// # let folder = tempfile::tempdir()?;
/// let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
///
/// let mut tx = database.write_tx()?;
/// database.app.seeded.set(&mut tx)?;
/// tx.commit()??;
///
/// assert!(database.app.seeded.is_set(&NoTx)?);
/// #
/// # Ok::<_, anyhow::Error>(())
/// ```
#[derive(Clone)]
pub struct Flag(RkyvSpace<(), ()>);

impl<V: RkyvValue> Slot<V> {
    /// Retrieves the value, archived, if it's set.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn get(&self, tx: &impl Readable) -> Result<Option<TrustedRkyv<V>>> {
        self.0.get(tx, ())
    }

    /// Retrieves the value, deserialized, if it's set.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't deserialize.
    pub fn read(&self, tx: &impl Readable) -> Result<Option<V>> {
        self.get(tx)?.map(|value| value.deserialize()).transpose()
    }

    /// Returns `true` if the value is set.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn is_set(&self, tx: &impl Readable) -> FjallResult<bool> {
        self.0.contains_key(tx, ())
    }

    /// Sets the value, replacing the one set if any.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the value doesn't encode, or if the space has a keyspace of its own, which can't hold the
    /// empty key it's stored under.
    pub fn set(&self, tx: &mut OptimisticWriteTx, value: impl TryToRkyvSlice<V>) -> Result<()> {
        self.0.insert(tx, (), value)
    }

    /// Clears the value.
    pub fn clear(&self, tx: &mut OptimisticWriteTx) {
        self.0.remove(tx, ());
    }

    /// Clears the value, returning it if it was set.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn take(&self, tx: &mut OptimisticWriteTx) -> Result<Option<TrustedRkyv<V>>> {
        self.0.take(tx, ())
    }

    /// Replaces the value with `value`, or clears it on `None`, returning the value `return_type` names. An unset value
    /// stays unset.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't encode.
    pub fn update(
        &self,
        tx: &mut OptimisticWriteTx,
        value: Option<impl TryToRkyvSlice<V>>,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>> {
        self.0.update(tx, (), value, return_type)
    }

    /// Replaces the value with what `update` returns, or clears it on `None`, returning the value `return_type` names.
    /// An unset value stays unset.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if the value doesn't encode.
    pub fn update_with<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        update: F,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(TrustedRkyvRef<'a, V>) -> Option<R>,
    {
        self.0.update_with(tx, (), update, return_type)
    }

    /// Replaces the value like [`update_with`](Self::update_with), with an `update` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if the value doesn't encode, or if `update` fails.
    pub fn try_update_with<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        update: F,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(TrustedRkyvRef<'a, V>) -> Result<Option<R>>,
    {
        self.0.try_update_with(tx, (), update, return_type)
    }

    /// Replaces the value with what `update` returns, or sets `value` if it's unset.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, or if a value is set in a keyspace of the
    /// space's own.
    pub fn update_or_insert<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        update: F,
        value: Option<impl TryToRkyvSlice<V>>,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(TrustedRkyvRef<'a, V>) -> Option<R>,
    {
        self.0.update_or_insert(tx, (), update, value, return_type)
    }

    /// Replaces the value with what `update` returns, or sets what `insert` returns if it's unset.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, or if a value is set in a keyspace of the
    /// space's own.
    pub fn update_or_insert_with<R1, R2, F1, F2>(
        &self,
        tx: &mut OptimisticWriteTx,
        update: F1,
        insert: F2,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>>
    where
        R1: TryToRkyvSlice<V>,
        R2: TryToRkyvSlice<V>,
        F1: for<'a> FnOnce(TrustedRkyvRef<'a, V>) -> Option<R1>,
        F2: FnOnce() -> Option<R2>,
    {
        self.0.update_or_insert_with(tx, (), update, insert, return_type)
    }

    /// Updates or sets like [`update_or_insert`](Self::update_or_insert), with an `update` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, if a value is set in a keyspace of the
    /// space's own, or if `update` fails.
    pub fn try_update_or_insert<R, F>(
        &self,
        tx: &mut OptimisticWriteTx,
        update: F,
        value: Option<impl TryToRkyvSlice<V>>,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(TrustedRkyvRef<'a, V>) -> Result<Option<R>>,
    {
        self.0.try_update_or_insert(tx, (), update, value, return_type)
    }

    /// Updates or sets like [`update_or_insert_with`](Self::update_or_insert_with), with closures that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, if a value is set in a keyspace of the
    /// space's own, or if a closure fails.
    pub fn try_update_or_insert_with<R1, R2, F1, F2>(
        &self,
        tx: &mut OptimisticWriteTx,
        update: F1,
        insert: F2,
        return_type: ReturnType,
    ) -> Result<Option<TrustedRkyv<V>>>
    where
        R1: TryToRkyvSlice<V>,
        R2: TryToRkyvSlice<V>,
        F1: for<'a> FnOnce(TrustedRkyvRef<'a, V>) -> Result<Option<R1>>,
        F2: FnOnce() -> Result<Option<R2>>,
    {
        self.0.try_update_or_insert_with(tx, (), update, insert, return_type)
    }

    /// Stores what `f` returns for the value, or for `None` if it's unset, returning the new value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, or if a value is set in a keyspace of the
    /// space's own.
    pub fn update_fetch<R, F>(&self, tx: &mut OptimisticWriteTx, f: F) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(Option<TrustedRkyvRef<'a, V>>) -> Option<R>,
    {
        self.0.update_fetch(tx, (), f)
    }

    /// Stores what `f` returns for the value, or for `None` if it's unset, returning the old value.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, or if a value is set in a keyspace of the
    /// space's own.
    pub fn fetch_update<R, F>(&self, tx: &mut OptimisticWriteTx, f: F) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(Option<TrustedRkyvRef<'a, V>>) -> Option<R>,
    {
        self.0.fetch_update(tx, (), f)
    }

    /// Updates like [`update_fetch`](Self::update_fetch), with an `f` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, if a value is set in a keyspace of the
    /// space's own, or if `f` fails.
    pub fn try_update_fetch<R, F>(&self, tx: &mut OptimisticWriteTx, f: F) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(Option<TrustedRkyvRef<'a, V>>) -> Result<Option<R>>,
    {
        self.0.try_update_fetch(tx, (), f)
    }

    /// Updates like [`fetch_update`](Self::fetch_update), with an `f` that can fail.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if a value doesn't encode, if a value is set in a keyspace of the
    /// space's own, or if `f` fails.
    pub fn try_fetch_update<R, F>(&self, tx: &mut OptimisticWriteTx, f: F) -> Result<Option<TrustedRkyv<V>>>
    where
        R: TryToRkyvSlice<V>,
        F: for<'a> FnOnce(Option<TrustedRkyvRef<'a, V>>) -> Result<Option<R>>,
    {
        self.0.try_fetch_update(tx, (), f)
    }
}

impl Flag {
    /// Returns `true` if the flag is set.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn is_set(&self, tx: &impl Readable) -> FjallResult<bool> {
        self.0.contains_key(tx, ())
    }

    /// Sets the flag.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the space has a keyspace of its own, which can't hold the empty key it's stored under.
    pub fn set(&self, tx: &mut OptimisticWriteTx) -> Result<()> {
        self.0.insert(tx, (), ())
    }

    /// Clears the flag.
    pub fn clear(&self, tx: &mut OptimisticWriteTx) {
        self.0.remove(tx, ());
    }

    /// Clears the flag, returning whether it was set.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn take(&self, tx: &mut OptimisticWriteTx) -> FjallResult<bool> {
        let Some((keyspace, key)) = self.0.raw().readable_key::<()>(()) else {
            return Ok(false);
        };
        Ok(tx.take(keyspace, key)?.is_some())
    }
}

// Every trait below forwards to the inner `RkyvSpace<(), V>`, the hash included, and both are stored as one

impl<V: HashedTypeDef> SpaceType for Slot<V> {
    const KIND: SpaceKind = <RkyvSpace<(), V>>::KIND;
    const TYPE_HASHES: &'static [u128] = <RkyvSpace<(), V>>::TYPE_HASHES;
}

impl SpaceType for Flag {
    const KIND: SpaceKind = <RkyvSpace<(), ()>>::KIND;
    const TYPE_HASHES: &'static [u128] = <RkyvSpace<(), ()>>::TYPE_HASHES;
}

impl<V: RkyvValue + HashedTypeDef + OverseerValue> StageSpace for Slot<V> {
    type Options = Placement;

    fn placement(placement: &Placement) -> Option<Placement> {
        <RkyvSpace<(), V>>::placement(placement)
    }

    fn stage(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        RkyvSpace::stage_as::<Self>(group, name, placement).map(Self)
    }
}

impl StageSpace for Flag {
    type Options = Placement;

    fn placement(placement: &Placement) -> Option<Placement> {
        <RkyvSpace<(), ()>>::placement(placement)
    }

    fn stage(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        RkyvSpace::stage_as::<Self>(group, name, placement).map(Self)
    }
}

impl<V> sealed::Sealed for Slot<V> {}

impl sealed::Sealed for Flag {}

impl<V: RkyvValue> ReadSpace for Slot<V> {
    type Key = ();
    type Value = TrustedRkyv<V>;
    type ValueRef<'a> = TrustedRkyvRef<'a, V>;
    type Codec = RkyvCodec<V>;

    fn raw(&self) -> &RawSpace {
        self.0.raw()
    }

    fn decode_value(stored: Slice) -> Result<TrustedRkyv<V>> {
        <RkyvSpace<(), V>>::decode_value(stored)
    }

    fn decode_ref(stored: &Slice) -> Result<TrustedRkyvRef<'_, V>> {
        <RkyvSpace<(), V>>::decode_ref(stored)
    }
}

impl ReadSpace for Flag {
    type Key = ();
    type Value = TrustedRkyv<()>;
    type ValueRef<'a> = TrustedRkyvRef<'a, ()>;
    type Codec = RkyvCodec<()>;

    fn raw(&self) -> &RawSpace {
        self.0.raw()
    }

    fn decode_value(stored: Slice) -> Result<TrustedRkyv<()>> {
        <RkyvSpace<(), ()>>::decode_value(stored)
    }

    fn decode_ref(stored: &Slice) -> Result<TrustedRkyvRef<'_, ()>> {
        <RkyvSpace<(), ()>>::decode_ref(stored)
    }
}

impl<V: RkyvValue + HashedTypeDef> BuildSpace for Slot<V> {
    type Owned = V;

    fn frozen(raw: RawSpace) -> Self {
        Self(RkyvSpace::frozen(raw))
    }

    fn owned_value(stored: Slice) -> Result<V> {
        <RkyvSpace<(), V>>::owned_value(stored)
    }

    fn stored_value(value: V) -> Result<Slice> {
        <RkyvSpace<(), V>>::stored_value(value)
    }
}

impl BuildSpace for Flag {
    type Owned = ();

    fn frozen(raw: RawSpace) -> Self {
        Self(RkyvSpace::frozen(raw))
    }

    fn owned_value(stored: Slice) -> Result<()> {
        <RkyvSpace<(), ()>>::owned_value(stored)
    }

    fn stored_value(value: ()) -> Result<Slice> {
        <RkyvSpace<(), ()>>::stored_value(value)
    }
}
