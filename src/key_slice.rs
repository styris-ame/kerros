//! Whole keys, as every space method takes them.

use std::borrow::Cow;

use fjall::Slice;
use rkyv::string::ArchivedString;

use crate::{KeySource, KeyWriter};

pub(crate) mod sealed {
    use std::borrow::Cow;

    use rkyv::string::ArchivedString;

    use crate::{Key, KeySource, SpaceKey, SpaceKeyRef};

    pub trait SealedToKeySlice<T: KeySource<T>> {}
    impl<T: KeySource<T>> SealedToKeySlice<T> for SpaceKeyRef<'_, T> {}
    impl<T: KeySource<T>> SealedToKeySlice<T> for SpaceKey<T> {}
    impl<T: KeySource<T>> SealedToKeySlice<T> for &SpaceKeyRef<'_, T> {}
    impl<T: KeySource<T>> SealedToKeySlice<T> for &SpaceKey<T> {}
    impl<T: storekey::Encode + Key> SealedToKeySlice<T> for T {}
    impl<T: storekey::Encode + Key> SealedToKeySlice<T> for &T {}
    impl SealedToKeySlice<String> for &str {}
    impl SealedToKeySlice<String> for String {}
    impl SealedToKeySlice<String> for &String {}
    impl SealedToKeySlice<String> for ArchivedString {}
    impl SealedToKeySlice<String> for &ArchivedString {}
    impl SealedToKeySlice<String> for Cow<'_, str> {}
    impl<const N: usize> SealedToKeySlice<[u8; N]> for [u8; N] {}
    impl<const N: usize> SealedToKeySlice<[u8; N]> for &[u8; N] {}
}

/// Whole key of `T`, as the key, a reference to it, or a [`SpaceKey`](struct@crate::SpaceKey)
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a whole `{T}` key",
    label = "expected a `{T}`, a reference to one, or a key a space handed out",
    note = "leading fields of a key are a prefix, which only scans and range bounds take"
)]
pub trait ToKeySlice<T: KeySource<T>>: sealed::SealedToKeySlice<T> + Sized {
    /// The key as a space stores it, `scope` being whatever the space stores before every key
    #[doc(hidden)]
    fn to_stored(self, scope: &[u8]) -> Slice;

    /// Encodes the key.
    ///
    /// # Panics
    ///
    /// Panics if the key's `Encode` implementation returns an error.
    fn to_slice(self) -> Slice {
        self.to_stored(&[])
    }

    /// Encodes the key.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the key's `Encode` implementation returns an error.
    fn try_to_slice(self) -> anyhow::Result<Slice> {
        Ok(self.to_slice())
    }
}

/// `key` after `scope`, without copying it when there's no scope
pub(crate) fn scoped(scope: &[u8], key: &[u8]) -> Slice {
    if scope.is_empty() {
        key.into()
    } else {
        [scope, key].concat().into()
    }
}

/// Raw `String` keys are stored as their UTF-8 bytes, whatever holds them
macro_rules! string_keys {
    ($($ty:ty),+) => {$(
        impl ToKeySlice<String> for $ty {
            fn to_stored(self, scope: &[u8]) -> Slice {
                scoped(scope, AsRef::<str>::as_ref(&self).as_bytes())
            }
        }
    )+};
}

string_keys!(String, &str, &String, ArchivedString, &ArchivedString, Cow<'_, str>);

impl<const N: usize> ToKeySlice<[u8; N]> for [u8; N] {
    fn to_stored(self, scope: &[u8]) -> Slice {
        scoped(scope, &self)
    }
}

impl<const N: usize> ToKeySlice<[u8; N]> for &[u8; N] {
    fn to_stored(self, scope: &[u8]) -> Slice {
        scoped(scope, self)
    }
}

fn encode_storekey<T: storekey::Encode + ?Sized>(scope: &[u8], key: &T) -> Slice {
    let mut out = scope.to_vec();
    KeyWriter::new(&mut out).encode(key);
    out.into()
}

fn try_encode_storekey<T: storekey::Encode + ?Sized>(key: &T) -> anyhow::Result<Slice> {
    Ok(storekey::encode_vec(key).map_err(anyhow::Error::from_boxed)?.into())
}

impl<T: storekey::Encode + crate::Key> ToKeySlice<T> for T {
    fn to_stored(self, scope: &[u8]) -> Slice {
        encode_storekey(scope, &self)
    }

    fn try_to_slice(self) -> anyhow::Result<Slice> {
        try_encode_storekey(&self)
    }
}

impl<T: storekey::Encode + crate::Key> ToKeySlice<T> for &T {
    fn to_stored(self, scope: &[u8]) -> Slice {
        encode_storekey(scope, self)
    }

    fn try_to_slice(self) -> anyhow::Result<Slice> {
        try_encode_storekey(self)
    }
}
