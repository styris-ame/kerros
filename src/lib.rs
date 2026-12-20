//! Kerros is a schema-driven storage layer over [fjall](https://github.com/fjall-rs/fjall). It features:
//!
//! - Typed spaces declared in one schema struct, which every open checks the store against
//! - Zero-copy reads of rkyv values, and keys scanned by their leading fields
//! - [`Slot`] and [`Flag`] spaces of one value, read and written without a key
//! - Typed migrations, checked at compile time and run at startup
//! - Derived spaces, rebuilt by the app instead of migrated
//! - Backups into `.tar.zst` archives while the store keeps serving
//! - Large blobs streamed in chunks, and blobs kept alive by holds
//! - Spaces sharing one keyspace, or each in a keyspace of its own
//! - Full-text search spaces (optional)
//! - An HTTP API to browse and edit every space (optional)
//!
//! It is not:
//!
//! - A standalone database server
//! - A relational database or query engine
//! - A schemaless store
//!
//! For the migrations guide, see [`migrations`].
//!
//! ## Basic usage
//!
//! ```
//! use kerros::prelude::*;
//! use kerros::{Database, DatabaseConfig, NoTx, PersistMode, RkyvSpace, Schema, SpaceGroup};
//!
//! #[derive(SpaceGroup)]
//! struct ContactSpaces {
//!     names: RkyvSpace<u32, String>,
//! }
//!
//! // The field names the group's spaces, as `contacts/names`
//! #[derive(Schema)]
//! struct Spaces {
//!     contacts: ContactSpaces,
//! }
//!
//! # let folder = tempfile::tempdir()?;
//! // Opens the store, or creates it, and checks every space against the schema
//! let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
//!
//! // Every write goes through a transaction
//! let mut tx = database.write_tx()?;
//! database.contacts.names.insert(&mut tx, 1, &"Ada".to_owned())?;
//! database.contacts.names.insert(&mut tx, 2, &"Grace".to_owned())?;
//! tx.commit()??;
//!
//! // Reads go through a transaction, a snapshot, or `NoTx` for the latest data
//! let name = database.contacts.names.get(&NoTx, 1)?;
//! # assert_eq!(name.unwrap().as_str(), "Ada");
//!
//! // Search by range, backwards
//! for row in database.contacts.names.range(&NoTx, 1..=2).rev() {
//!     let (id, name) = row?;
//!     // ...
//! #   assert_eq!(name.as_str(), ["Ada", "Grace"][id.get() as usize - 1]);
//! }
//!
//! // Sync the journal to disk
//! database.persist(PersistMode::SyncAll)?;
//! #
//! # Ok::<_, anyhow::Error>(())
//! ```

#![deny(missing_docs)]

// The derives name the crate `::kerros`, which this makes work in its own code too
extern crate self as kerros;

use anyhow::Result;
#[cfg(feature = "derive")]
pub use kerros_derive::{Migration, Schema, SpaceGroup, SpaceKey};

pub mod alias_space;
mod batch;
mod build;
mod crash;
mod database;
mod estimate;
pub mod held_blob_space;
mod history;
pub mod key;
pub mod key_slice;
pub mod large_blob_space;
mod layout;
mod meta;
mod migration;
#[doc = include_str!("../docs/migrations.md")]
pub mod migrations {}
#[cfg(feature = "overseer")]
pub mod overseer;
pub mod placement;
pub mod prefix;
pub mod rkyv_space;
mod schema;
#[cfg(feature = "search")]
pub mod search;
pub mod slot;
pub mod space;
pub mod space_type;
pub mod store_key;
pub mod store_space;

pub use alias_space::AliasSpace;
pub use build::{Build, Collision, Frozen, MergeRows, Pending};
pub use database::{
    BACKUP_SUFFIX, BackupEntry, BackupProgress, BackupSettings, Database, DatabaseConfig, Handle, StillOpen, is_backup_archive,
    is_pre_migration_archive, list_backups, pack_prerestore_snapshot,
};
pub use estimate::SpaceEstimate;
pub use held_blob_space::{HeldBlobOptions, HeldBlobSpace, HoldList, HoldReason, Variant};
pub use key::Key;
pub use key_slice::ToKeySlice;
pub use large_blob_space::{
    BlobTx, BlobWriteTx, ChunkSize, LargeBlobReader, LargeBlobSpace, LargeBlobWriter, PartialBlob, StagedBlob,
};
pub use migration::{
    Add, BuildSpace, Change, Discard, Lock, Migration, MigrationDecl, MigrationSpaces, OpDecl, OpKind, Read, Remove, Rename,
    RenameSpace, TypeDecl, Via,
};
#[cfg(feature = "overseer")]
pub use overseer::{OverseerKey, OverseerStoreValue, OverseerValue};
pub use placement::{BlobOptions, Dedicated, Placement, SHARED_SEPARATION_THRESHOLD};
pub use prefix::{EncodesLike, KeyPrefix, KeyRange, KeyWriter, Prefix, encode_key};
pub use rkyv_space::{RkyvSpace, RkyvValue, TryToRkyvSlice};
pub use schema::{GroupDecl, Schema, SpaceDecl};
pub use slot::{Flag, Slot};

/// Overseer's bounds with the `overseer` feature off, met by every `'static` type
#[cfg(not(feature = "overseer"))]
mod overseer_disabled {
    /// Key type Overseer could show, which is every `'static` type with the `overseer` feature off
    pub trait OverseerKey: 'static {}
    impl<T: ?Sized + 'static> OverseerKey for T {}

    /// Value type Overseer could show, which is every `'static` type with the `overseer` feature off
    pub trait OverseerValue: 'static {}
    impl<T: ?Sized + 'static> OverseerValue for T {}

    /// Store space value Overseer could show, which is every `'static` type with the `overseer` feature off
    pub trait OverseerStoreValue<M>: 'static {}
    impl<T: ?Sized + 'static> OverseerStoreValue<()> for T {}
}
#[cfg(not(feature = "overseer"))]
pub use overseer_disabled::{OverseerKey, OverseerStoreValue, OverseerValue};
#[cfg(feature = "search")]
pub use search::{DEFAULT_MIN_TOKEN_LENGTH, ParsedQuery, SearchSpace, WordSpan, parse_query, tokenize, tokenize_spans};
pub use space::{
    AliasCodec, DataGuard, Guarded, IntoStored, Keys, Pairs, ReadSpace, RkyvCodec, Row, StoreCodec, Values, WriteSpace,
};
pub use space_type::{SpaceKind, SpaceType};
pub use store_key::{SpaceKey, SpaceKeyRef};
pub use store_space::StoreSpace;

pub mod optimistic_tx;
pub use optimistic_tx::{AsReadable, NoTx, Readable};

/// fjall's types, with `Error` and `Result` renamed so a glob import can't shadow `std`'s
pub use fjall::{Conflict, Error as FjallError, OptimisticWriteTx, PersistMode, Result as FjallResult, Slice, Snapshot};

/// Read and write traits of every space of rows
pub mod prelude {
    pub use crate::{ReadSpace, WriteSpace};
}

/// Items the derives reach through this crate
#[doc(hidden)]
pub mod __private {
    pub use migrateable::Derivation;
    pub use {anyhow, migrateable, storekey};

    pub use crate::build::{Discarded, Freeze, OldSpaces, Target, target, via_from, via_try_from};
    pub use crate::database::{DatabaseInitializer, SpaceGroup, StageSpace, placement};
    pub use crate::history::{History, capacity, predecessor, prune_point, replay};
    pub use crate::layout::{MigrationRunner, runner};
    pub use crate::migration::{DeclarationHash, DerivedMigration, HasVariants, MigrationTargets, Wrapper};
    pub use crate::schema::StageGroup;

    /// The options of a `SpaceGroup` field that leaves them out
    #[diagnostic::on_unimplemented(
        message = "`{Self}` has no default, so this space needs `#[space(options = ...)]`",
        label = "no `#[space(options = ...)]` for this space"
    )]
    pub trait DefaultOptions {
        fn default_options() -> Self;
    }

    impl<T: Default> DefaultOptions for T {
        fn default_options() -> Self {
            T::default()
        }
    }
}

pub(crate) const WRITE_BUFFER_CAP: u64 = 1024 * 1024 * 48;

/// Blocks until the write buffer drops below [`WRITE_BUFFER_CAP`]. The buffer counts
/// active memtables too, and those only get flushed once something rotates them, so a
/// buffer sitting entirely in active memtables would never drain on its own. If we've
/// been waiting with no flushes in flight, rotate everything to unstick it.
pub(crate) fn wait_for_write_buffer(database: &fjall::Database) {
    let mut idle_ticks = 0u32;
    let mut last_buffer_size = database.write_buffer_size();
    let mut lowest_buffer_size = last_buffer_size;
    while last_buffer_size > WRITE_BUFFER_CAP {
        let buffer_size = database.write_buffer_size();

        if database.outstanding_flushes() == 0 && buffer_size >= lowest_buffer_size {
            idle_ticks += 1;
            if idle_ticks >= 10 {
                idle_ticks = 0;
                for name in database.list_keyspace_names() {
                    if let Ok(keyspace) = database.keyspace(&name, fjall::KeyspaceCreateOptions::default) {
                        let _ = keyspace.rotate_memtable();
                    }
                }
            }
        } else {
            idle_ticks = 0;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));

        if buffer_size < lowest_buffer_size {
            lowest_buffer_size = buffer_size;
        }
        last_buffer_size = buffer_size;
    }
}

#[cfg(test)]
mod tests;

/// The harness, the suites and the benchmarks kerros is tested with. Never on in a release.
#[cfg(feature = "testkit")]
#[allow(missing_docs)]
pub mod testkit;

/// Value an update returns
#[derive(Default)]
pub enum ReturnType {
    /// Value before the update
    #[default]
    OldValue,
    /// Value after the update
    NewValue,
}

pub(crate) mod key_source {
    use crate::Key;

    pub trait SealedKeySource<T> {}

    impl<T: storekey::Encode + Key> SealedKeySource<T> for T {}
    impl<T: storekey::Encode + Key> SealedKeySource<T> for &T {}
    impl<const N: usize> SealedKeySource<[u8; N]> for [u8; N] {}
    impl<const N: usize> SealedKeySource<[u8; N]> for &[u8; N] {}
    impl SealedKeySource<String> for String {}
    impl SealedKeySource<String> for &str {}
}

/// Key type of a space, either a [`Key`], a `String` or a byte array
pub trait KeySource<T>: key_source::SealedKeySource<T> {
    /// Type a stored key decodes to
    type GetType<'a>;

    /// Decodes a stored key.
    ///
    /// # Errors
    ///
    /// Will return `Err` if `slice` isn't a key of this type.
    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>>;

    /// Decodes a key the space stored itself.
    ///
    /// # Panics
    ///
    /// Panics if `slice` isn't a key of this type.
    fn decode<'a>(slice: &'a [u8]) -> Self::GetType<'a> {
        Self::try_decode(slice).unwrap_or_else(|error| {
            panic!("Key decoding failed for {}: {error} (key: {})", std::any::type_name::<T>(), shown_bytes(slice))
        })
    }

    /// Decodes `slice` and writes the key it holds back out, handing `prefixes` every prefix `#[derive(SpaceKey)]`
    /// generates for it, so Overseer's key check can compare both with the stored bytes
    #[cfg(feature = "overseer")]
    #[doc(hidden)]
    fn reencode(slice: &[u8], prefixes: impl FnMut(&[u8])) -> Result<Vec<u8>>;
}

/// The most bytes of a key an error shows
const SHOWN_BYTES: usize = 256;

/// `bytes` as hex, cut off after [`SHOWN_BYTES`], or `(empty)`, like the key of a [`Slot`]
pub(crate) fn shown_bytes(bytes: &[u8]) -> String {
    let shown = hex::encode(&bytes[..bytes.len().min(SHOWN_BYTES)]);
    match bytes.len() {
        0 => "(empty)".to_owned(),
        length if length > SHOWN_BYTES => format!("{shown}… ({length} bytes)"),
        _ => shown,
    }
}

fn decode_array<const N: usize>(slice: &[u8]) -> Result<[u8; N]> {
    slice.try_into().map_err(|_| anyhow::anyhow!("Expected a {N}-byte key, got {} bytes", slice.len()))
}

fn decode_string(slice: &[u8]) -> Result<String> {
    Ok(String::from_utf8(slice.to_vec())?)
}

fn decode_storekey<'a, T: storekey::BorrowDecode<'a>>(slice: &'a [u8]) -> Result<T> {
    Ok(storekey::decode_borrow(slice)?)
}

#[cfg(feature = "overseer")]
fn reencode_storekey<T: Key>(slice: &[u8], prefixes: impl FnMut(&[u8])) -> Result<Vec<u8>> {
    let key: T::Borrowed<'_> = decode_storekey(slice)?;
    key.leading_prefixes(prefixes);
    Ok(encode_key(&key))
}

impl<const N: usize> KeySource<[u8; N]> for [u8; N] {
    type GetType<'a> = [u8; N];

    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>> {
        decode_array(slice)
    }

    #[cfg(feature = "overseer")]
    fn reencode(slice: &[u8], _: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        Ok(decode_array::<N>(slice)?.to_vec())
    }
}
impl<const N: usize> KeySource<[u8; N]> for &[u8; N] {
    type GetType<'a> = [u8; N];

    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>> {
        decode_array(slice)
    }

    #[cfg(feature = "overseer")]
    fn reencode(slice: &[u8], _: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        Ok(decode_array::<N>(slice)?.to_vec())
    }
}
impl KeySource<String> for String {
    type GetType<'a> = String;

    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>> {
        decode_string(slice)
    }

    #[cfg(feature = "overseer")]
    fn reencode(slice: &[u8], _: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        Ok(decode_string(slice)?.into_bytes())
    }
}
impl KeySource<String> for &str {
    type GetType<'a> = String;

    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>> {
        decode_string(slice)
    }

    #[cfg(feature = "overseer")]
    fn reencode(slice: &[u8], _: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        Ok(decode_string(slice)?.into_bytes())
    }
}
impl<T: storekey::Encode + Key> KeySource<T> for T {
    type GetType<'a> = T::Borrowed<'a>;

    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>> {
        decode_storekey(slice)
    }

    #[cfg(feature = "overseer")]
    fn reencode(slice: &[u8], prefixes: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        reencode_storekey::<T>(slice, prefixes)
    }
}
impl<T: storekey::Encode + Key> KeySource<T> for &T {
    type GetType<'a> = T::Borrowed<'a>;

    fn try_decode<'a>(slice: &'a [u8]) -> Result<Self::GetType<'a>> {
        decode_storekey(slice)
    }

    #[cfg(feature = "overseer")]
    fn reencode(slice: &[u8], prefixes: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        reencode_storekey::<T>(slice, prefixes)
    }
}
