//! Transactions, snapshots and [`NoTx`], which every read goes through.

use std::ops::RangeBounds;

use fjall::{Iter, OptimisticTxDatabase, OptimisticTxKeyspace, OptimisticWriteTx, Slice, Snapshot};

/// Readable view, either a transaction, a snapshot or [`NoTx`]
///
/// Can be implemented through [`AsReadable`].
pub trait Readable {
    #[doc(hidden)]
    fn get<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<Option<Slice>>;
    #[doc(hidden)]
    fn contains_key<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<bool>;
    #[doc(hidden)]
    fn iter(&self, database: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace) -> Iter;
    #[doc(hidden)]
    fn prefix<K: AsRef<[u8]>>(&self, database: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace, prefix: K) -> Iter;
    #[doc(hidden)]
    fn range<K: AsRef<[u8]>, R: RangeBounds<K>>(
        &self,
        database: &OptimisticTxDatabase,
        keyspace: &OptimisticTxKeyspace,
        range: R,
    ) -> Iter;
    #[doc(hidden)]
    fn size_of<K: AsRef<[u8]>>(
        &self,
        database: &OptimisticTxDatabase,
        keyspace: &OptimisticTxKeyspace,
        key: K,
    ) -> fjall::Result<Option<u32>>;
}

/// Wrapper of a [`Readable`], which makes it readable too
///
/// # Examples
///
/// ```
/// struct AppTransaction {
///     inner: kerros::OptimisticWriteTx,
/// }
///
/// impl kerros::AsReadable for AppTransaction {
///     type Inner = kerros::OptimisticWriteTx;
///
///     fn readable(&self) -> &kerros::OptimisticWriteTx {
///         &self.inner
///     }
/// }
/// ```
pub trait AsReadable {
    /// Wrapped readable type
    type Inner: Readable;

    /// Returns the wrapped readable.
    fn readable(&self) -> &Self::Inner;
}

impl<T: AsReadable> Readable for T {
    fn get<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<Option<Slice>> {
        self.readable().get(keyspace, key)
    }
    fn contains_key<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<bool> {
        self.readable().contains_key(keyspace, key)
    }
    fn iter(&self, database: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace) -> Iter {
        self.readable().iter(database, keyspace)
    }
    fn prefix<K: AsRef<[u8]>>(&self, database: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace, prefix: K) -> Iter {
        self.readable().prefix(database, keyspace, prefix)
    }
    fn range<K: AsRef<[u8]>, R: RangeBounds<K>>(
        &self,
        database: &OptimisticTxDatabase,
        keyspace: &OptimisticTxKeyspace,
        range: R,
    ) -> Iter {
        self.readable().range(database, keyspace, range)
    }
    fn size_of<K: AsRef<[u8]>>(
        &self,
        database: &OptimisticTxDatabase,
        keyspace: &OptimisticTxKeyspace,
        key: K,
    ) -> fjall::Result<Option<u32>> {
        self.readable().size_of(database, keyspace, key)
    }
}

/// Readable of the latest data, outside any transaction
pub struct NoTx;

impl Readable for NoTx {
    fn get<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<Option<Slice>> {
        keyspace.get(key)
    }
    fn contains_key<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<bool> {
        keyspace.contains_key(key)
    }
    fn iter(&self, database: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace) -> Iter {
        fjall::Readable::iter(&database.read_tx(), keyspace)
    }
    fn prefix<K: AsRef<[u8]>>(&self, database: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace, prefix: K) -> Iter {
        fjall::Readable::prefix(&database.read_tx(), keyspace, prefix)
    }
    fn range<K: AsRef<[u8]>, R: RangeBounds<K>>(
        &self,
        database: &OptimisticTxDatabase,
        keyspace: &OptimisticTxKeyspace,
        range: R,
    ) -> Iter {
        fjall::Readable::range(&database.read_tx(), keyspace, range)
    }
    fn size_of<K: AsRef<[u8]>>(
        &self,
        _database: &OptimisticTxDatabase,
        keyspace: &OptimisticTxKeyspace,
        key: K,
    ) -> fjall::Result<Option<u32>> {
        keyspace.size_of(key)
    }
}

/// fjall's transactions and snapshots read through their own `Readable`, and need no database
macro_rules! readable_through_fjall {
    ($($readable:ty),+) => {$(
        impl Readable for $readable {
            fn get<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<Option<Slice>> {
                fjall::Readable::get(self, keyspace, key)
            }
            fn contains_key<K: AsRef<[u8]>>(&self, keyspace: &OptimisticTxKeyspace, key: K) -> fjall::Result<bool> {
                fjall::Readable::contains_key(self, keyspace, key)
            }
            fn iter(&self, _: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace) -> Iter {
                fjall::Readable::iter(self, keyspace)
            }
            fn prefix<K: AsRef<[u8]>>(&self, _: &OptimisticTxDatabase, keyspace: &OptimisticTxKeyspace, prefix: K) -> Iter {
                fjall::Readable::prefix(self, keyspace, prefix)
            }
            fn range<K: AsRef<[u8]>, R: RangeBounds<K>>(
                &self,
                _: &OptimisticTxDatabase,
                keyspace: &OptimisticTxKeyspace,
                range: R,
            ) -> Iter {
                fjall::Readable::range(self, keyspace, range)
            }
            fn size_of<K: AsRef<[u8]>>(
                &self,
                _: &OptimisticTxDatabase,
                keyspace: &OptimisticTxKeyspace,
                key: K,
            ) -> fjall::Result<Option<u32>> {
                fjall::Readable::size_of(self, keyspace, key)
            }
        }
    )+};
}

readable_through_fjall!(OptimisticWriteTx, Snapshot);
