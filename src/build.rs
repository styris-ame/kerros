//! Builders of the spaces a migration creates or changes.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use fjall::{OptimisticTxDatabase, Slice};

use crate::migration::{BuildKey, BuildSpace, RenameSpace};
use crate::space::{RawSpace, ReadSpace, sealed};
use crate::space_type::{Declared, SpaceType};
use crate::{HeldBlobSpace, LargeBlobSpace};

/// Read-only space a migration builds from, unchanged until the migration commits
///
/// Reads through `NoTx` are consistent. A space the database doesn't hold reads as empty.
pub struct Frozen<S> {
    space: S,
    /// Its full name, by which the engine knows the old spaces a builder reads
    name: &'static str,
}

impl<S> sealed::Sealed for Frozen<S> {}

impl<S: ReadSpace> ReadSpace for Frozen<S> {
    type Key = S::Key;
    type Value = S::Value;
    type ValueRef<'a> = S::ValueRef<'a>;
    type Codec = S::Codec;

    fn raw(&self) -> &RawSpace {
        self.space.raw()
    }

    fn decode_value(stored: Slice) -> Result<S::Value> {
        S::decode_value(stored)
    }

    fn decode_ref(stored: &Slice) -> Result<S::ValueRef<'_>> {
        S::decode_ref(stored)
    }
}

impl<'a, S: BuildSpace> Frozen<S> {
    /// Builds every row's value with `f`, keeping its key.
    pub fn map<V>(&'a self, f: impl Fn(S::Key, S::Owned) -> Result<V> + 'a) -> Build<'a, S::Key, V> {
        Build::of(self.source(move |key, value, emit| emit(None, f(key, value)?)))
    }

    /// Builds every row's value with `f` like [`map`](Self::map), dropping the rows `f` returns `None` for.
    pub fn filter_map<V>(&'a self, f: impl Fn(S::Key, S::Owned) -> Result<Option<V>> + 'a) -> Build<'a, S::Key, V> {
        Build::of(self.source(move |key, value, emit| match f(key, value)? {
            Some(value) => emit(None, value),
            None => Ok(()),
        }))
    }

    /// Copies every row unchanged.
    pub fn copy(&'a self) -> Build<'a, S::Key, S::Owned> {
        Build::of(self.source(|_, value, emit| emit(None, value)))
    }

    /// Builds every row's key and value with `f`, which may give two rows the same key.
    pub fn rekey<K, V>(&'a self, f: impl Fn(S::Key, S::Owned) -> Result<(K, V)> + 'a) -> Pending<'a, K, V> {
        Pending::of(self.source(move |key, value, emit| {
            let (key, value) = f(key, value)?;
            emit(Some(key), value)
        }))
    }

    /// Builds every row's key and value like [`rekey`](Self::rekey), dropping the rows `f` returns `None` for.
    pub fn filter_rekey<K, V>(&'a self, f: impl Fn(S::Key, S::Owned) -> Result<Option<(K, V)>> + 'a) -> Pending<'a, K, V> {
        Pending::of(self.source(move |key, value, emit| match f(key, value)? {
            Some((key, value)) => emit(Some(key), value),
            None => Ok(()),
        }))
    }

    /// Builds any number of rows from every row with `f`, which may give two rows the same key.
    pub fn flat_map<K, V, I: IntoIterator<Item = (K, V)>>(
        &'a self,
        f: impl Fn(S::Key, S::Owned) -> Result<I> + 'a,
    ) -> Pending<'a, K, V> {
        Pending::of(
            self.source(move |key, value, emit| f(key, value)?.into_iter().try_for_each(|(key, value)| emit(Some(key), value))),
        )
    }

    /// This space as the one source of rows `make` makes of each of its rows, handed their key and value as a builder
    /// takes them
    fn source<K, V>(&'a self, make: impl Fn(S::Key, S::Owned, &mut Emit<'_, K, V>) -> Result<()> + 'a) -> Rows<'a, K, V> {
        let rows: MakeRows<'a, K, V> =
            Box::new(move |key, value, emit| make(S::Key::owned_key(key)?, S::owned_value(value)?, emit));
        Rows {
            sources: vec![Source::Scanned {
                name: self.name,
                space: self.space.raw(),
                rows,
            }],
            ..Rows::default()
        }
    }
}

/// Where a builder hands each row it makes: under the row's own key when it's `None`, since a builder that keeps the
/// keys has them as stored already, or under a new one
type Emit<'e, K, V> = dyn FnMut(Option<K>, V) -> Result<()> + 'e;

/// What a builder makes of one stored row of its source, given the key without the space's id and the value
type MakeRows<'a, K, V> = Box<dyn Fn(&[u8], Slice, &mut Emit<'_, K, V>) -> Result<()> + 'a>;

/// Source of a builder's rows
enum Source<'a, K, V> {
    /// An old space it scans in key order, and what it makes of each row
    Scanned {
        name: &'static str,
        space: &'a RawSpace,
        rows: MakeRows<'a, K, V>,
    },
    /// Rows given as they are, by [`Build::rows`]
    Fixed(BTreeMap<K, V>),
}

/// What [`Build`] and [`Pending`] are made of. They only differ in whether the rows can be built as they are.
struct Rows<'a, K, V> {
    /// In chain order, which is the order their rows arrive in
    sources: Vec<Source<'a, K, V>>,
    /// The full names `.consuming` named
    consuming: Vec<&'static str>,
    rule: Option<Collision<'a, K, V>>,
    /// Whether a builder with a collision rule of its own was chained in or given another, which nothing could honour:
    /// the engine refuses it before reading anything
    rules_nested: bool,
}

impl<K, V> Default for Rows<'_, K, V> {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            consuming: Vec::new(),
            rule: None,
            rules_nested: false,
        }
    }
}

impl<'a, K, V> Rows<'a, K, V> {
    fn chain(mut self, other: Self) -> Self {
        self.rules_nested |= other.rules_nested || self.rule.is_some() || other.rule.is_some();
        self.rule = None;
        self.sources.extend(other.sources);
        self.consuming.extend(other.consuming);
        self
    }

    fn consuming<S>(mut self, space: &Frozen<S>) -> Self {
        self.consuming.push(space.name);
        self
    }
}

/// Builder of a migration's new space of `K` keys and `V` values, from the rows of its sources
///
/// Rows arrive in `chain` order, each source's in key order.
#[must_use = "a builder is a field of the migration's `New`"]
pub struct Build<'a, K, V> {
    rows: Rows<'a, K, V>,
}

impl<'a, K, V> Build<'a, K, V> {
    fn of(rows: Rows<'a, K, V>) -> Self {
        Self {
            rows,
        }
    }

    /// Creates a builder of an empty space.
    pub fn empty() -> Self {
        Self::of(Rows::default())
    }

    /// Appends `other`'s rows, which may share keys with these.
    pub fn chain(self, other: impl Into<Pending<'a, K, V>>) -> Pending<'a, K, V> {
        Pending::from(self).chain(other)
    }

    /// Marks `space`, a removed or changed space the closures read by key or prefix, as consumed by this builder.
    pub fn consuming<S: BuildSpace>(self, space: &'a Frozen<S>) -> Self {
        Self::of(self.rows.consuming(space))
    }
}

impl<'a, K: Ord, V> Build<'a, K, V> {
    /// Creates a builder of `rows`, given as they are.
    ///
    /// A migration fails on two of them whose keys encode alike. They don't count as reading an old space, which a
    /// `Change` needs.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use kerros::{Add, Build, Migration, RkyvSpace};
    ///
    /// #[derive(Migration)]
    /// #[migration(group = users)]
    /// pub struct AddRoles {
    ///     roles: Add<RkyvSpace<u32, String>>,
    /// }
    ///
    /// impl Migration for AddRoles {
    ///     fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
    ///         Self::New {
    ///             roles: Build::rows(BTreeMap::from([(1, "Admin".to_owned()), (2, "Staff".to_owned())])),
    ///         }
    ///     }
    /// }
    /// ```
    pub fn rows(rows: BTreeMap<K, V>) -> Self {
        Self::of(Rows {
            sources: vec![Source::Fixed(rows)],
            ..Rows::default()
        })
    }
}

impl<'a, V> Build<'a, (), V> {
    /// Creates a builder of one row, for a [`Slot`](crate::Slot) or a [`Flag`](crate::Flag).
    ///
    /// # Examples
    ///
    /// ```
    /// use kerros::{Add, Build, Flag, Migration};
    ///
    /// #[derive(Migration)]
    /// #[migration(group = app)]
    /// pub struct AddSeeded {
    ///     seeded: Add<Flag>,
    /// }
    ///
    /// impl Migration for AddSeeded {
    ///     fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
    ///         Self::New {
    ///             seeded: Build::one(()),
    ///         }
    ///     }
    /// }
    /// ```
    pub fn one(value: V) -> Self {
        Self::rows(BTreeMap::from([((), value)]))
    }
}

/// Rows that may share keys, made a [`Build`] by [`on_collision`](Self::on_collision)
#[must_use = "rows that can collide need `.on_collision(…)` to build a space"]
pub struct Pending<'a, K, V> {
    rows: Rows<'a, K, V>,
}

impl<'a, K, V> From<Build<'a, K, V>> for Pending<'a, K, V> {
    fn from(build: Build<'a, K, V>) -> Self {
        Self::of(build.rows)
    }
}

impl<'a, K, V> Pending<'a, K, V> {
    fn of(rows: Rows<'a, K, V>) -> Self {
        Self {
            rows,
        }
    }

    /// Appends `other`'s rows.
    pub fn chain(self, other: impl Into<Pending<'a, K, V>>) -> Self {
        Self::of(self.rows.chain(other.into().rows))
    }

    /// Sets the rule for two rows with the same key, returning the [`Build`].
    ///
    /// The rule covers every row, and must follow the last `chain`. A migration whose builder chains in another rule
    /// fails before reading anything.
    pub fn on_collision(mut self, rule: Collision<'a, K, V>) -> Build<'a, K, V> {
        self.rows.rules_nested |= self.rows.rule.replace(rule).is_some();
        Build::of(self.rows)
    }

    /// Marks `space` as consumed by this builder, as [`Build::consuming`] does.
    pub fn consuming<S: BuildSpace>(self, space: &'a Frozen<S>) -> Self {
        Self::of(self.rows.consuming(space))
    }
}

/// Rule for two rows of a [`Pending`] with the same key
pub enum Collision<'a, K, V> {
    /// Fails the migration
    Fail,
    /// Merges the row already built with the arriving one, as in `Merge(Box::new(|_, first, _| Ok(first)))`
    Merge(MergeRows<'a, K, V>),
}

/// Merge of two rows with the same key, given the key, the first value and the second
pub type MergeRows<'a, K, V> = Box<dyn Fn(&K, V, V) -> Result<V> + 'a>;

/// A space a migration builds, as the engine runs it: with keys and values as they're stored, so targets of every
/// type run through the same code
#[doc(hidden)]
pub struct Target<'a> {
    /// Its full name
    pub(crate) space: &'static str,
    pub(crate) declared: Declared,
    pub(crate) sources: Vec<TargetSource<'a>>,
    pub(crate) consuming: Vec<&'static str>,
    /// How a key that comes twice is settled, or `None` when keys come once from one source, which skips the check
    pub(crate) rule: Option<TargetRule<'a>>,
    pub(crate) rules_nested: bool,
}

impl Target<'_> {
    /// Whether it reads the old space `name` as a source or names it with `.consuming`
    pub(crate) fn takes(&self, name: &str) -> bool {
        self.sources.iter().any(|source| source.name() == Some(name)) || self.consuming.contains(&name)
    }
}

/// One source of a target's rows
pub(crate) enum TargetSource<'a> {
    /// An old space it scans, and what it makes of each row
    Scanned {
        name: &'static str,
        space: &'a RawSpace,
        rows: StoredRows<'a>,
    },
    /// Rows given as they are, by [`Build::rows`]
    Fixed(FixedRows<'a>),
}

impl TargetSource<'_> {
    /// The full name of the old space it scans, or `None` for fixed rows
    pub(crate) fn name(&self) -> Option<&'static str> {
        match self {
            Self::Scanned {
                name,
                ..
            } => Some(name),
            Self::Fixed(_) => None,
        }
    }

    /// Its name in messages and logs
    pub(crate) fn shown(&self) -> String {
        match self.name() {
            Some(name) => format!("`{name}`"),
            None => "fixed rows".to_owned(),
        }
    }
}

/// What a target makes of a stored row, given its key without the space's id and its value, handing each row it makes
/// to the last argument as it's stored
pub(crate) type StoredRows<'a> = Box<dyn Fn(&[u8], Slice, &mut dyn FnMut(Slice, Slice) -> Result<()>) -> Result<()> + 'a>;

/// A target's fixed rows, handing each to the argument as it's stored, in the map's order. It hands them over once, as
/// the target is built, and nothing after.
pub(crate) type FixedRows<'a> = Box<dyn Fn(&mut dyn FnMut(Slice, Slice) -> Result<()>) -> Result<()> + 'a>;

/// A target's [`Collision`] rule, over stored keys and values
pub(crate) enum TargetRule<'a> {
    Fail,
    Merge(StoredMerge<'a>),
}

/// [`MergeRows`] over a stored key and stored values
pub(crate) type StoredMerge<'a> = Box<dyn Fn(&[u8], Slice, Slice) -> Result<Slice> + 'a>;

/// `build` as the engine runs it, building the space `space` of type `T`
#[doc(hidden)]
pub fn target<'a, T>(space: &'static str, build: Build<'a, T::Key, T::Owned>) -> Target<'a>
where
    T: BuildSpace<Key: 'a, Owned: 'a>,
{
    let Rows {
        sources,
        consuming,
        rule,
        rules_nested,
    } = build.rows;
    let sources = sources
        .into_iter()
        .map(|source| match source {
            Source::Scanned {
                name,
                space,
                rows: make,
            } => TargetSource::Scanned {
                name,
                space,
                rows: Box::new(move |body, value, emit| {
                    make(body, value, &mut |key, value| {
                        let key = match key {
                            Some(key) => key.stored_key()?,
                            None => Slice::from(body),
                        };
                        emit(key, T::stored_value(value)?)
                    })
                }),
            },
            Source::Fixed(rows) => {
                let rows = Cell::new(rows);
                TargetSource::Fixed(Box::new(move |emit| {
                    rows.take().into_iter().try_for_each(|(key, value)| emit(key.stored_key()?, T::stored_value(value)?))
                }))
            }
        })
        .collect();
    let rule = rule.map(|rule| match rule {
        Collision::Fail => TargetRule::Fail,
        Collision::Merge(merge) => TargetRule::Merge(Box::new(move |key, there, arriving| {
            let key = T::Key::owned_key(key)?;
            T::stored_value(merge(&key, T::owned_value(there)?, T::owned_value(arriving)?)?)
        })),
    });
    Target {
        space,
        declared: Declared::of::<T>(),
        sources,
        consuming,
        rule,
        rules_nested,
    }
}

/// The old spaces of a migration as the store has them, by full name. One it has no entry for reads as empty.
#[doc(hidden)]
pub struct OldSpaces {
    database: OptimisticTxDatabase,
    spaces: HashMap<&'static str, RawSpace>,
}

impl OldSpaces {
    pub(crate) fn new(database: &OptimisticTxDatabase, spaces: HashMap<&'static str, RawSpace>) -> Self {
        Self {
            database: database.clone(),
            spaces,
        }
    }
}

/// A field of a migration's `Old`, which the engine makes from the store
#[doc(hidden)]
pub trait Freeze {
    fn freeze(spaces: &OldSpaces, name: &'static str) -> Self;
}

impl<S: BuildSpace> Freeze for Frozen<S> {
    fn freeze(spaces: &OldSpaces, name: &'static str) -> Self {
        let raw = spaces.spaces.get(name).cloned().unwrap_or_else(|| RawSpace::absent(&spaces.database));
        Self {
            space: S::frozen(raw),
            name,
        }
    }
}

impl Freeze for () {
    fn freeze(_: &OldSpaces, _: &'static str) -> Self {}
}

/// What a migration's `Old` holds for a space it discards: the space frozen, when it's one of rows a builder could still
/// read, and nothing for a blob or search space
#[doc(hidden)]
pub trait Discarded: SpaceType {
    type Frozen: Freeze;
}

impl<S: BuildSpace> Discarded for S {
    type Frozen = Frozen<S>;
}

impl<K: migrateable::HashedTypeDef> Discarded for LargeBlobSpace<K> {
    type Frozen = ();
}

impl<K: migrateable::HashedTypeDef, H: migrateable::HashedTypeDef, R: migrateable::HashedTypeDef> Discarded
    for HeldBlobSpace<K, H, R>
{
    type Frozen = ();
}

#[cfg(feature = "search")]
impl<K: migrateable::HashedTypeDef> Discarded for crate::SearchSpace<K> {
    type Frozen = ();
}

// One impl per space rather than one over every `BuildSpace`, so a space that can't be renamed is reported as that
macro_rules! renamed_as_rows {
    ($($space:ident<$($param:ident),*>),*) => {
        $(impl<$($param),*> RenameSpace for crate::$space<$($param),*> where Self: BuildSpace {
            type Frozen = Frozen<Self>;
        })*
    };
}

renamed_as_rows!(RkyvSpace<K, V>, StoreSpace<K, V>, AliasSpace<K, V>, Slot<V>);

impl RenameSpace for crate::Flag {
    type Frozen = Frozen<Self>;
}

impl<K: migrateable::HashedTypeDef> RenameSpace for LargeBlobSpace<K> {
    type Frozen = ();
}

impl<K: migrateable::HashedTypeDef, H: migrateable::HashedTypeDef, R: migrateable::HashedTypeDef> RenameSpace
    for HeldBlobSpace<K, H, R>
{
    type Frozen = ();
}

/// The builder `#[migration(via = From)]` stands for
#[doc(hidden)]
pub fn via_from<'a, Old, New>(old: &'a Frozen<Old>) -> Build<'a, New::Key, New::Owned>
where
    Old: BuildSpace,
    New: BuildSpace + ReadSpace<Key = Old::Key>,
    New::Owned: From<Old::Owned>,
{
    old.map(|_, value| Ok(value.into()))
}

/// The builder `#[migration(via = TryFrom)]` stands for
#[doc(hidden)]
pub fn via_try_from<'a, Old, New>(old: &'a Frozen<Old>) -> Build<'a, New::Key, New::Owned>
where
    Old: BuildSpace,
    New: BuildSpace + ReadSpace<Key = Old::Key>,
    New::Owned: TryFrom<Old::Owned, Error: Into<anyhow::Error>>,
{
    old.map(|_, value| value.try_into().map_err(Into::into))
}
