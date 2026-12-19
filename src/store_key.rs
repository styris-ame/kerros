//! Keys read from a space, decoded on demand.

use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use fjall::Slice;

use crate::key_slice::scoped;
use crate::{KeyPrefix, KeySource, ToKeySlice};

/// Key read from a space, sharing the stored bytes
pub struct SpaceKey<T: KeySource<T>> {
    stored: Slice,
    start: usize,
    _key: PhantomData<fn() -> T>,
}

impl<T: KeySource<T>> SpaceKey<T> {
    /// A key whose body starts `start` bytes into `stored`
    pub(crate) fn stored(stored: Slice, start: usize) -> Self {
        Self {
            stored,
            start,
            _key: PhantomData,
        }
    }

    /// A key that's all body
    pub(crate) fn new(body: Slice) -> Self {
        Self::stored(body, 0)
    }

    /// Decodes the key.
    ///
    /// # Panics
    ///
    /// Panics if the stored key doesn't decode.
    pub fn get(&self) -> T::GetType<'_> {
        T::decode(self.body())
    }

    /// Returns the key's encoding.
    pub fn get_slice(&self) -> &[u8] {
        self.body()
    }

    /// Returns the key's encoding as a `Slice`.
    pub fn into_slice(self) -> Slice {
        self.to_slice()
    }

    fn body(&self) -> &[u8] {
        &self.stored[self.start..]
    }
}

impl<T: KeySource<T>> Clone for SpaceKey<T> {
    fn clone(&self) -> Self {
        Self::stored(self.stored.clone(), self.start)
    }
}

impl<T: KeySource<T>> PartialEq for SpaceKey<T> {
    fn eq(&self, other: &Self) -> bool {
        self.body() == other.body()
    }
}

impl<T: KeySource<T>> Eq for SpaceKey<T> {}

impl<T: KeySource<T>> Hash for SpaceKey<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.body().hash(state);
    }
}

impl<T: KeySource<T>> std::fmt::Debug for SpaceKey<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SpaceKey({})", crate::shown_bytes(self.body()))
    }
}

/// [`SpaceKey`] borrowed from a stored value, as an alias's update closure receives it
pub struct SpaceKeyRef<'a, T: KeySource<T>> {
    stored: &'a Slice,
    start: usize,
    _key: PhantomData<fn() -> T>,
}

impl<'a, T: KeySource<T>> SpaceKeyRef<'a, T> {
    pub(crate) fn stored(stored: &'a Slice, start: usize) -> Self {
        Self {
            stored,
            start,
            _key: PhantomData,
        }
    }

    /// Decodes the key.
    ///
    /// # Panics
    ///
    /// Panics if the stored key doesn't decode.
    pub fn get(&self) -> T::GetType<'a> {
        T::decode(&self.stored[self.start..])
    }

    /// Returns the key's encoding.
    pub fn get_slice(&self) -> &'a [u8] {
        &self.stored[self.start..]
    }

    /// Returns an owned [`SpaceKey`] sharing the stored bytes.
    pub fn to_owned(&self) -> SpaceKey<T> {
        SpaceKey::stored(self.stored.clone(), self.start)
    }
}

impl<T: KeySource<T>> Clone for SpaceKeyRef<'_, T> {
    fn clone(&self) -> Self {
        Self::stored(self.stored, self.start)
    }
}

impl<T: KeySource<T>> PartialEq for SpaceKeyRef<'_, T> {
    fn eq(&self, other: &Self) -> bool {
        self.stored[self.start..] == other.stored[other.start..]
    }
}

impl<T: KeySource<T>> Eq for SpaceKeyRef<'_, T> {}

impl<T: KeySource<T>> Hash for SpaceKeyRef<'_, T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.stored[self.start..].hash(state);
    }
}

/// A handed-out key under `scope`. A key going back into the space it came from is already stored that way, so it
/// shares its bytes, and one from another space, like an alias's value, gets the scope of the space it goes into.
fn rescoped(stored: &Slice, start: usize, scope: &[u8]) -> Slice {
    if stored[..start] == *scope {
        stored.clone()
    } else {
        scoped(scope, &stored[start..])
    }
}

impl<T: KeySource<T>> ToKeySlice<T> for SpaceKey<T> {
    fn to_stored(self, scope: &[u8]) -> Slice {
        rescoped(&self.stored, self.start, scope)
    }
}

impl<T: KeySource<T>> ToKeySlice<T> for &SpaceKey<T> {
    fn to_stored(self, scope: &[u8]) -> Slice {
        rescoped(&self.stored, self.start, scope)
    }
}

impl<T: KeySource<T>> ToKeySlice<T> for SpaceKeyRef<'_, T> {
    fn to_stored(self, scope: &[u8]) -> Slice {
        rescoped(self.stored, self.start, scope)
    }
}

impl<T: KeySource<T>> ToKeySlice<T> for &SpaceKeyRef<'_, T> {
    fn to_stored(self, scope: &[u8]) -> Slice {
        rescoped(self.stored, self.start, scope)
    }
}

impl<T: KeySource<T>> KeyPrefix<T> for SpaceKey<T> {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.body());
    }

    fn is_whole_key(&self) -> bool {
        true
    }
}

impl<T: KeySource<T>> KeyPrefix<T> for SpaceKeyRef<'_, T> {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.stored[self.start..]);
    }

    fn is_whole_key(&self) -> bool {
        true
    }
}
