//! Typed prefixes and range bounds over a space's keys.

use std::borrow::Cow;
use std::fmt;
use std::iter::Flatten;
use std::marker::PhantomData;
use std::ops::{Bound, Range, RangeFrom, RangeFull, RangeInclusive, RangeTo, RangeToInclusive};

use fjall::{Guard, Iter, OptimisticTxKeyspace, OptimisticWriteTx};
use rkyv::string::ArchivedString;

use crate::space::MAX_STORED_KEY;

/// Prefix of `K` keys, either a whole key or a tuple of its leading fields
///
/// A prefix of leading fields matches every key with those fields equal. A raw `String` key has no fields, and its
/// prefix matches every key that starts with it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a prefix of `{K}` keys",
    label = "expected a whole `{K}` key, a tuple of its leading fields, or `()` for every key",
    note = "`#[derive(SpaceKey)]` gives a struct key a prefix for each tuple of its leading fields, and usually for its first field alone"
)]
pub trait KeyPrefix<K> {
    /// Appends the bytes every key under this prefix starts with, as the space stores them
    fn write_prefix(&self, out: &mut Vec<u8>);

    /// Returns `true` if this is a whole key.
    fn is_whole_key(&self) -> bool;
}

impl<K, P: KeyPrefix<K> + ?Sized> KeyPrefix<K> for &P {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        P::write_prefix(self, out);
    }

    fn is_whole_key(&self) -> bool {
        P::is_whole_key(self)
    }
}

/// Empty prefix, which matches every key and is the whole key of a `()`-keyed space
impl<K> KeyPrefix<K> for () {
    fn write_prefix(&self, _out: &mut Vec<u8>) {}

    fn is_whole_key(&self) -> bool {
        false
    }
}

/// Raw `String` keys are stored as their UTF-8 bytes, so each stand-in `ToKeySlice<String>` takes is a whole key.
macro_rules! whole_string_keys {
    ($($ty:ty),+) => {$(
        impl KeyPrefix<String> for $ty {
            fn write_prefix(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(self.as_bytes());
            }

            fn is_whole_key(&self) -> bool {
                true
            }
        }
    )+};
}

whole_string_keys!(str, String, Cow<'_, str>, ArchivedString);

impl<const N: usize> KeyPrefix<[u8; N]> for [u8; N] {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self);
    }

    fn is_whole_key(&self) -> bool {
        true
    }
}

/// Encoded [`KeyPrefix`] of `K` keys
pub struct Prefix<K> {
    bytes: Vec<u8>,
    whole_key: bool,
    _key: PhantomData<fn() -> K>,
}

impl<K> Prefix<K> {
    /// Encodes `prefix`.
    pub fn new<P: KeyPrefix<K>>(prefix: P) -> Self {
        let mut bytes = Vec::new();
        prefix.write_prefix(&mut bytes);
        Self {
            bytes,
            whole_key: prefix.is_whole_key(),
            _key: PhantomData,
        }
    }

    /// Returns the empty prefix, which matches every key.
    pub fn all() -> Self {
        Self::new(())
    }
}

impl<K> KeyPrefix<K> for Prefix<K> {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.bytes);
    }

    fn is_whole_key(&self) -> bool {
        self.whole_key
    }
}

impl<K> Clone for Prefix<K> {
    fn clone(&self) -> Self {
        Self {
            bytes: self.bytes.clone(),
            whole_key: self.whole_key,
            _key: PhantomData,
        }
    }
}

impl<K> PartialEq for Prefix<K> {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes && self.whole_key == other.whole_key
    }
}

impl<K> Eq for Prefix<K> {}

impl<K> fmt::Debug for Prefix<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prefix").field("bytes", &self.bytes).field("whole_key", &self.whole_key).finish()
    }
}

/// Bounds of a range scan, from any std range of [`KeyPrefix`] or a `(Bound<P>, Bound<P>)`
///
/// A whole key bound is that key, as in `BTreeMap::range`. A bound of leading fields covers every key under them.
/// `Excluded((id,))` starts after every key with that `id`, and `..=(id,)` includes them all.
pub struct KeyRange<K> {
    start: Bound<Prefix<K>>,
    end: Bound<Prefix<K>>,
}

/// Bounds over a space's stored keys
pub(crate) type StoredBounds = (Bound<Vec<u8>>, Bound<Vec<u8>>);

impl<K> KeyRange<K> {
    fn new<P: KeyPrefix<K>>(start: Bound<P>, end: Bound<P>) -> Self {
        Self {
            start: start.map(Prefix::new),
            end: end.map(Prefix::new),
        }
    }

    /// The bounds over stored keys that start with `scope`, which is whatever a space puts before every key, or `None`
    /// when the range can't hold any key
    pub(crate) fn stored_bounds(&self, scope: &[u8]) -> Option<StoredBounds> {
        let stored = |prefix: &Prefix<K>| [scope, &prefix.bytes].concat();
        let start = match &self.start {
            Bound::Unbounded => scope.to_vec(),
            Bound::Included(prefix) => stored(prefix),
            Bound::Excluded(prefix) if prefix.whole_key => {
                let mut next_key = stored(prefix);
                next_key.push(0);
                next_key
            }
            Bound::Excluded(prefix) => successor(stored(prefix))?,
        };
        let end = match &self.end {
            Bound::Unbounded => successor(scope.to_vec()).map_or(Bound::Unbounded, Bound::Excluded),
            Bound::Included(prefix) if prefix.whole_key => Bound::Included(stored(prefix)),
            Bound::Included(prefix) => successor(stored(prefix)).map_or(Bound::Unbounded, Bound::Excluded),
            Bound::Excluded(prefix) => Bound::Excluded(stored(prefix)),
        };
        let empty = match &end {
            Bound::Included(end) => start > *end,
            Bound::Excluded(end) => start >= *end,
            Bound::Unbounded => false,
        };
        (!empty).then_some((Bound::Included(start), end))
    }
}

/// The first byte string after every one that starts with `bytes`, or `None` when nothing comes after them
pub(crate) fn successor(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    while let Some(last) = bytes.pop() {
        if last < u8::MAX {
            bytes.push(last + 1);
            return Some(bytes);
        }
    }
    None
}

/// Whether bounds over stored keys can hold any key
pub(crate) fn holds_any(start: &Bound<Vec<u8>>, end: &Bound<Vec<u8>>) -> bool {
    match (start, end) {
        (Bound::Included(start), Bound::Included(end)) => start <= end,
        (Bound::Included(start) | Bound::Excluded(start), Bound::Included(end) | Bound::Excluded(end)) => start < end,
        _ => true,
    }
}

/// `bounds` with each bound past the longest key a tree holds replaced by one that takes in the same keys, since
/// lsm-tree can't seek to it, or `None` when they hold no key. A key that fits is past a longer start only when it's past
/// the start's first 65,535 bytes, and before a longer end only when it's at most those bytes.
pub(crate) fn clamped((start, end): StoredBounds) -> Option<StoredBounds> {
    let start = match start {
        Bound::Included(start) | Bound::Excluded(start) if start.len() > MAX_STORED_KEY => {
            Bound::Excluded(start[..MAX_STORED_KEY].to_vec())
        }
        start => start,
    };
    let end = match end {
        Bound::Included(end) | Bound::Excluded(end) if end.len() > MAX_STORED_KEY => {
            Bound::Included(end[..MAX_STORED_KEY].to_vec())
        }
        end => end,
    };
    holds_any(&start, &end).then_some((start, end))
}

/// Bounds over every key that starts with `prefix`
pub(crate) fn prefix_bounds(prefix: Vec<u8>) -> StoredBounds {
    let end = successor(prefix.clone()).map_or(Bound::Unbounded, Bound::Excluded);
    (Bound::Included(prefix), end)
}

/// The stored bytes a scan of `prefix` matches keys against, `scope` being whatever the space puts before every key
pub(crate) fn stored_prefix<K>(scope: &[u8], prefix: impl KeyPrefix<K>) -> Vec<u8> {
    let mut stored = scope.to_vec();
    prefix.write_prefix(&mut stored);
    stored
}

/// A range scan, which reads nothing at all for a range that can't hold a key
pub(crate) type RangeIter = Flatten<std::option::IntoIter<Iter>>;

/// Removes every key `scan` reads and returns how many it removed. Reading them through the transaction makes the
/// removal conflict with a concurrent write under the scan, as any read would.
pub(crate) fn remove_scanned(
    tx: &mut OptimisticWriteTx,
    keyspace: &OptimisticTxKeyspace,
    scan: RangeIter,
) -> fjall::Result<usize> {
    let keys = scan.map(Guard::key).collect::<fjall::Result<Vec<_>>>()?;
    let count = keys.len();
    for key in keys {
        tx.remove(keyspace, key);
    }
    Ok(count)
}

impl<K> Clone for KeyRange<K> {
    fn clone(&self) -> Self {
        Self {
            start: self.start.clone(),
            end: self.end.clone(),
        }
    }
}

impl<K> fmt::Debug for KeyRange<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRange").field("start", &self.start).field("end", &self.end).finish()
    }
}

impl<K, P: KeyPrefix<K>> From<(Bound<P>, Bound<P>)> for KeyRange<K> {
    fn from((start, end): (Bound<P>, Bound<P>)) -> Self {
        Self::new(start, end)
    }
}

impl<K, P: KeyPrefix<K>> From<Range<P>> for KeyRange<K> {
    fn from(range: Range<P>) -> Self {
        Self::new(Bound::Included(range.start), Bound::Excluded(range.end))
    }
}

impl<K, P: KeyPrefix<K>> From<RangeInclusive<P>> for KeyRange<K> {
    fn from(range: RangeInclusive<P>) -> Self {
        let (start, end) = range.into_inner();
        Self::new(Bound::Included(start), Bound::Included(end))
    }
}

impl<K, P: KeyPrefix<K>> From<RangeFrom<P>> for KeyRange<K> {
    fn from(range: RangeFrom<P>) -> Self {
        Self::new(Bound::Included(range.start), Bound::Unbounded)
    }
}

impl<K, P: KeyPrefix<K>> From<RangeTo<P>> for KeyRange<K> {
    fn from(range: RangeTo<P>) -> Self {
        Self::new(Bound::Unbounded, Bound::Excluded(range.end))
    }
}

impl<K, P: KeyPrefix<K>> From<RangeToInclusive<P>> for KeyRange<K> {
    fn from(range: RangeToInclusive<P>) -> Self {
        Self::new(Bound::Unbounded, Bound::Included(range.end))
    }
}

impl<K> From<RangeFull> for KeyRange<K> {
    fn from(_: RangeFull) -> Self {
        Self::new::<()>(Bound::Unbounded, Bound::Unbounded)
    }
}

/// Writer of key fields, encoding them as a derived key does
///
/// Every field of one key must go through the same writer to encode as stored.
pub struct KeyWriter<'a>(storekey::Writer<&'a mut Vec<u8>>);

impl<'a> KeyWriter<'a> {
    /// Creates a writer appending to `out`.
    pub fn new(out: &'a mut Vec<u8>) -> Self {
        Self(storekey::Writer::new(out))
    }

    /// Writes `value` as storekey encodes it.
    ///
    /// # Panics
    ///
    /// Panics if `value`'s `Encode` implementation returns an error.
    pub fn encode<T: storekey::Encode + ?Sized>(&mut self, value: &T) {
        if let Err(error) = value.encode(&mut self.0) {
            panic!("Key encoding failed for {}: {error}", std::any::type_name::<T>());
        }
    }
}

/// Encodes `key` as stored, which sorts as the space does.
///
/// # Panics
///
/// Panics if `key`'s `Encode` implementation returns an error.
pub fn encode_key<K: storekey::Encode + ?Sized>(key: &K) -> Vec<u8> {
    let mut out = Vec::new();
    KeyWriter::new(&mut out).encode(key);
    out
}

/// Value that encodes as a field of type `T`, letting a prefix borrow it
pub trait EncodesLike<T> {
    /// Writes the value as a `T` field.
    fn encode_like(&self, writer: &mut KeyWriter<'_>);
}

impl<T: storekey::Encode> EncodesLike<T> for T {
    fn encode_like(&self, writer: &mut KeyWriter<'_>) {
        writer.encode(self);
    }
}

impl<T: storekey::Encode> EncodesLike<T> for &T {
    fn encode_like(&self, writer: &mut KeyWriter<'_>) {
        writer.encode(*self);
    }
}

/// Every storekey string encodes the same, whatever holds it
macro_rules! encodes_like_str {
    ($([$($lifetime:lifetime)?] $target:ty, for $ty:ty;)+) => {$(
        impl$(<$lifetime>)? EncodesLike<$target> for $ty {
            fn encode_like(&self, writer: &mut KeyWriter<'_>) {
                writer.encode(AsRef::<str>::as_ref(self));
            }
        }
    )+};
}

encodes_like_str! {
    [] String, for &str;
    [] String, for Cow<'_, str>;
    [] String, for ArchivedString;
    [] String, for &ArchivedString;
    ['a] Cow<'a, str>, for &str;
    ['a] Cow<'a, str>, for String;
    ['a] Cow<'a, str>, for &String;
}

impl EncodesLike<Vec<u8>> for &[u8] {
    fn encode_like(&self, writer: &mut KeyWriter<'_>) {
        writer.encode(*self);
    }
}
