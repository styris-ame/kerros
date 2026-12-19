//! Migrations, each a `#[derive(Migration)]` struct of the spaces it touches.

use std::marker::PhantomData;

use anyhow::Result;
use fjall::Slice;

use crate::build::{Freeze, OldSpaces, Target};
use crate::space::{RawSpace, ReadSpace};
use crate::space_type::SpaceType;
use crate::{KeySource, ToKeySlice};

/// Space of rows a migration can read or build
///
/// A blob space can only be renamed or discarded, and a search space only discarded.
#[diagnostic::on_unimplemented(
    message = "a migration can't read or build `{Self}`",
    label = "not a space of rows",
    note = "an `RkyvSpace`, `Slot`, `Flag`, `StoreSpace` or `AliasSpace` can be. A blob space can only be renamed or discarded, and a search space only discarded."
)]
pub trait BuildSpace: ReadSpace<Key: BuildKey> + SpaceType {
    /// Owned value type a builder's closures take and return
    type Owned;

    /// The space whose rows `raw` locates, for a migration to read
    #[doc(hidden)]
    fn frozen(raw: RawSpace) -> Self;

    /// A stored value as a builder takes it
    #[doc(hidden)]
    fn owned_value(stored: Slice) -> Result<Self::Owned>;

    /// A value a builder gave, as the space stores it
    #[doc(hidden)]
    fn stored_value(value: Self::Owned) -> Result<Slice>;
}

/// A key a builder takes and gives owned: one that decodes to itself, borrowing nothing from the stored bytes
#[doc(hidden)]
pub trait BuildKey: Sized {
    fn owned_key(body: &[u8]) -> Result<Self>;

    fn stored_key(&self) -> Result<Slice>;
}

impl<K> BuildKey for K
where
    K: for<'a> KeySource<K, GetType<'a> = K>,
    for<'a> &'a K: ToKeySlice<K>,
{
    fn owned_key(body: &[u8]) -> Result<K> {
        K::try_decode(body)
    }

    fn stored_key(&self) -> Result<Slice> {
        self.try_to_slice()
    }
}

/// Space a migration reads and leaves as it is
pub struct Read<S: BuildSpace>(PhantomData<fn() -> S>);

/// Space a migration rebuilds from `Old` to `New` under the same name
///
/// A builder must read its old rows, unless `#[migration(via = From)]` or `via = TryFrom` converts each value.
pub struct Change<Old: BuildSpace, New: BuildSpace>(PhantomData<fn() -> (Old, New)>);

/// Space a migration creates with a builder
pub struct Add<S: BuildSpace>(PhantomData<fn() -> S>);

/// Space a migration removes, whose rows a builder must read as a source or name with
/// [`consuming`](crate::Build::consuming)
pub struct Remove<S: BuildSpace>(PhantomData<fn() -> S>);

/// Space a migration deletes with all its rows, a blob or search space included
pub struct Discard<S: SpaceType>(PhantomData<fn() -> S>);

/// Space a migration renames to `#[migration(to = "...")]`, a name in its group or a `group/space`
///
/// A held blob space's variants are renamed with `#[migration(variants("old" = "new", ...))]`, with or without `to`. A
/// rename only moves the space's entries in the store's records. Its rows, blobs included, stay where they are.
///
/// # Examples
///
/// ```
/// use kerros::{HeldBlobSpace, LargeBlobSpace, Migration, Rename};
///
/// #[derive(Migration)]
/// #[migration(group = files)]
/// pub struct RenameFiles {
///     #[migration(to = "media/thumbnails")]
///     previews: Rename<LargeBlobSpace<u32>>,
///     #[migration(variants("blobs" = "display", "originals" = "original"))]
///     uploads: Rename<HeldBlobSpace<u32, u32, u8>>,
/// }
/// ```
pub struct Rename<S: RenameSpace>(PhantomData<fn() -> S>);

/// Space a migration can rename: a space of rows, or a blob space
#[diagnostic::on_unimplemented(
    message = "a migration can't rename `{Self}`",
    label = "not a space a migration renames",
    note = "an `RkyvSpace`, `Slot`, `Flag`, `StoreSpace`, `AliasSpace`, `LargeBlobSpace` or `HeldBlobSpace` can be, and a search space can only be dropped, with `Discard`"
)]
pub trait RenameSpace: SpaceType {
    /// What a migration's `Old` holds for the space: the space frozen, when it's one of rows a builder can read, and
    /// nothing for a blob space
    #[doc(hidden)]
    type Frozen: Freeze;
}

/// Space whose variants a `Rename` can rename, which only a held blob space has
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no variants to rename",
    label = "`variants` names a held blob space's variants",
    note = "only a `HeldBlobSpace` has variants"
)]
pub trait HasVariants {}

/// Migration of stored data, as a `#[derive(Migration)]` struct of the spaces it touches
///
/// [`build`](Self::build) says how each new space is made. The derive implements it for a migration that builds
/// nothing.
///
/// # Examples
///
/// ```
/// use kerros::prelude::*;
/// use kerros::{Add, Migration, MigrationSpaces, NoTx, Read, RkyvSpace};
///
/// #[derive(Migration)]
/// #[migration(group = contacts)]
/// pub struct MarkNotedContacts {
///     contacts: Read<RkyvSpace<u32, String>>,
///     notes: Read<RkyvSpace<u32, String>>,
///     noted: Add<RkyvSpace<u32, bool>>,
/// }
///
/// impl Migration for MarkNotedContacts {
///     fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
///         Self::New {
///             noted: old.contacts.map(|id, _| Ok(old.notes.contains_key(&NoTx, id)?)),
///         }
///     }
/// }
///
/// assert_eq!(MarkNotedContacts::DECLARATION.ops[1].space, "contacts/noted");
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `build`",
    label = "a listed migration runs, so it needs a `build`",
    note = "implement `Migration` for it, whose `build` says how each new space is made. `#[derive(Migration)]` only \
            implements it for a migration with nothing to build."
)]
pub trait Migration: MigrationTargets {
    /// Returns one [`Build`](crate::Build) per field of `New`, describing how its space is built from `old`.
    ///
    /// Runs before any row is read. Reads belong in the builders' closures.
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a>;
}

/// Declaration and spaces of a migration, implemented only by `#[derive(Migration)]`
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a migration",
    label = "every entry of `migrations = [...]` is a migration",
    note = "derive `Migration` on it"
)]
pub trait MigrationSpaces: DerivedMigration {
    /// Declaration of the migration
    const DECLARATION: MigrationDecl;
    /// [`Frozen`](crate::Frozen) spaces the migration reads, one per field but an `Add`
    type Old;
    /// One [`Build`](crate::Build) per `Add`, and per `Change` without `via`
    type New<'a>;
}

/// A migration's declaration hash on its own, which [`MigrationDecl::hash`] reads. `#[derive(Migration)]` implements it
/// apart from the declaration, which holds the lock, so a lock can name the hash it was taken of without a cycle.
#[doc(hidden)]
pub trait DeclarationHash {
    const DECLARATION_HASH: u128;
}

/// What `#[derive(Migration)]` implements alongside [`MigrationSpaces`], so nothing else does
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` implements `MigrationSpaces` by hand",
    note = "derive `Migration` instead, which declares the spaces and gives the builder them from the same fields"
)]
pub trait DerivedMigration {}

/// How the engine runs what `#[derive(Migration)]` declares: it hands the builder its old spaces, and takes every
/// space the migration builds, its `via` conversions included
#[doc(hidden)]
#[diagnostic::on_unimplemented(message = "`{Self}` isn't a migration", note = "derive `Migration` on it")]
pub trait MigrationTargets: MigrationSpaces {
    /// Each old space as `spaces` has it, which reads as empty when the store has none
    fn freeze(spaces: &OldSpaces) -> Self::Old;

    /// Every space the migration builds, as `new` and the `via` conversions describe them
    fn targets<'a>(old: &'a Self::Old, new: Self::New<'a>) -> Vec<Target<'a>>;
}

/// Declaration of a migration, as `#[derive(Migration)]` generates it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MigrationDecl {
    /// Name of the struct
    pub name: &'static str,
    /// Path of the struct, as `module::path::Name`
    pub path: &'static str,
    /// Group of the fields
    pub group: Option<&'static str>,
    /// Operation on each space, ordered by full name
    pub ops: &'static [OpDecl],
    /// Hash of every operation's kind, space, types, `to`, `via` and variants
    pub hash: u128,
    /// Lock of the migration
    pub lock: Lock,
}

impl MigrationDecl {
    /// Returns the migration's identity in the history, given the identity of the migration listed before it.
    ///
    /// A locked migration's identity comes from its lock alone.
    pub const fn identity(&self, predecessor: Option<u128>) -> u128 {
        let (hash, after) = match self.lock {
            Lock::Locked {
                hash,
                after,
            } => (hash, after),
            Lock::Unlocked => (self.hash, predecessor),
        };
        match after {
            Some(after) => migrateable::fold_hashes(hash, &[after]),
            None => hash,
        }
    }

    /// What it does to the space `name`, if it names it
    pub(crate) fn op(&self, name: &str) -> Option<&OpDecl> {
        self.ops.iter().find(|op| op.space == name)
    }
}

/// Lock of a migration, from its `#[locked(...)]` attribute
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// Not locked, free to change
    Unlocked,
    /// Locked, failing to compile once its declaration changes
    Locked {
        /// Declaration hash at the time of locking
        hash: u128,
        /// Identity of the migration listed before it at the time of locking
        after: Option<u128>,
    },
}

/// Operation of a migration on one space
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpDecl {
    /// Kind of the operation
    pub kind: OpKind,
    /// Field of the migration
    pub field: &'static str,
    /// Full name of the space, as `group/space`
    pub space: &'static str,
    /// Type before the migration, for every kind but `Add`
    pub old_type: Option<TypeDecl>,
    /// Type after a `Change` or an `Add`
    pub new_type: Option<TypeDecl>,
    /// New full name of a `Rename`, or `None` for one that only renames a held blob space's variants
    pub to: Option<&'static str>,
    /// Conversion of a `Change`
    pub via: Via,
    /// Variants a `Rename` of a held blob space gives new names, each as `(old, new)`
    pub variants: &'static [(&'static str, &'static str)],
}

impl OpDecl {
    /// Whether the space keeps its name through the op: it's read, changed, or only has its variants renamed
    pub(crate) const fn keeps_name(&self) -> bool {
        matches!(self.kind, OpKind::Read | OpKind::Change) || matches!((self.kind, self.to), (OpKind::Rename, None))
    }
}

/// Kind of a migration's operation, named after its wrapper
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    /// [`Read`]
    Read,
    /// [`Change`]
    Change,
    /// [`Add`]
    Add,
    /// [`Remove`]
    Remove,
    /// [`Discard`]
    Discard,
    /// [`Rename`]
    Rename,
}

/// Type of a space in a migration
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeDecl {
    /// [`SpaceType::HASH`] of the type
    pub hash: u128,
    /// Type as written
    pub type_text: &'static str,
}

/// Conversion of a `Change` without a builder
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// No conversion, the migration has a builder
    None,
    /// Each value converts with `From`
    From,
    /// Each value converts with `TryFrom`, failing the migration on an error
    TryFrom,
}

/// A wrapper as the derive declares one. A migration struct is never built, so the derive builds and reads one in a
/// `const`, as the compiler would otherwise warn its fields are never read.
#[doc(hidden)]
pub trait Wrapper {
    const DECLARED: Self;
}

macro_rules! wrappers {
    ($($wrapper:ident<$($space:ident),*>: $bound:ident;)*) => {
        $(impl<$($space: $bound),*> Wrapper for $wrapper<$($space),*> {
            const DECLARED: Self = Self(PhantomData);
        })*
    };
}

wrappers! {
    Read<S>: BuildSpace;
    Change<Old, New>: BuildSpace;
    Add<S>: BuildSpace;
    Remove<S>: BuildSpace;
    Discard<S>: SpaceType;
    Rename<S>: RenameSpace;
}
