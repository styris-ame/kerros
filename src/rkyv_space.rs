//! Spaces of rkyv-archived values, read in place.

use std::marker::PhantomData;

use anyhow::Result;
use bytes::Bytes;
use derive_where::derive_where;
use easy_rkyv::{Rkyv, TrustedRkyv, TrustedRkyvImpl, TrustedRkyvRef};
use fjall::Slice;
use migrateable::HashedTypeDef;
use rkyv::api::high::{HighDeserializer, HighSerializer, HighValidator};
use rkyv::bytecheck::CheckBytes;
use rkyv::ser::allocator::ArenaHandle;
use rkyv::{Archive, Deserialize, Portable, Serialize, rancor};

use crate::database::{SpaceGroup, StageSpace};
use crate::migration::{BuildKey, BuildSpace};
use crate::placement::Placement;
use crate::space::{RawSpace, ReadSpace, RkyvCodec, WriteSpace, sealed};
use crate::space_type::{SpaceKind, SpaceType};
use crate::{KeySource, OverseerKey, OverseerValue};

/// Value type rkyv can archive, validate and deserialize
pub trait RkyvValue:
    Archive<
        Archived: Portable
                      + Deserialize<Self, HighDeserializer<rancor::Error>>
                      + for<'a> CheckBytes<HighValidator<'a, rancor::Error>>,
    > + for<'a> Serialize<HighSerializer<Vec<u8>, ArenaHandle<'a>, rancor::Error>>
    + Sized
{
}

impl<T> RkyvValue for T where
    T: Archive<
            Archived: Portable
                          + Deserialize<T, HighDeserializer<rancor::Error>>
                          + for<'a> CheckBytes<HighValidator<'a, rancor::Error>>,
        > + for<'a> Serialize<HighSerializer<Vec<u8>, ArenaHandle<'a>, rancor::Error>>
{
}

/// `V` value an rkyv space can store, as the value, a reference to it, or its archived bytes
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't an rkyv `{V}`",
    label = "expected a `{V}`, a reference to one, or its archive as a `TrustedRkyv` or `TrustedRkyvRef`"
)]
pub trait TryToRkyvSlice<V> {
    /// Returns the archived bytes.
    ///
    /// # Errors
    ///
    /// Will return `Err` if archiving fails.
    fn try_to_slice(self) -> Result<Slice>;
}

impl<V: RkyvValue> TryToRkyvSlice<V> for TrustedRkyv<V, Slice> {
    fn try_to_slice(self) -> Result<Slice> {
        Ok(self.into_bytes())
    }
}

impl<V: RkyvValue> TryToRkyvSlice<V> for TrustedRkyv<V, Vec<u8>> {
    fn try_to_slice(self) -> Result<Slice> {
        Ok(self.into_bytes().into())
    }
}

impl<V: RkyvValue> TryToRkyvSlice<V> for TrustedRkyv<V, Bytes> {
    #[cfg(feature = "bytes")]
    fn try_to_slice(self) -> Result<Slice> {
        Ok(self.into_bytes().into())
    }

    #[cfg(not(feature = "bytes"))]
    fn try_to_slice(self) -> Result<Slice> {
        Ok(self.into_bytes().to_vec().into())
    }
}

impl<V: RkyvValue> TryToRkyvSlice<V> for TrustedRkyvRef<'_, V> {
    fn try_to_slice(self) -> Result<Slice> {
        Ok(TrustedRkyvImpl::bytes(&self).into())
    }
}

impl<V: RkyvValue> TryToRkyvSlice<V> for V {
    fn try_to_slice(self) -> Result<Slice> {
        Ok(Rkyv::serialize(&self)?.into())
    }
}

impl<V: RkyvValue> TryToRkyvSlice<V> for &V {
    fn try_to_slice(self) -> Result<Slice> {
        Ok(Rkyv::serialize(self)?.into())
    }
}

/// Space of `K` keys and rkyv-archived `V` values
#[derive_where(Clone)]
pub struct RkyvSpace<K, V> {
    raw: RawSpace,
    _types: PhantomData<fn() -> (K, V)>,
}

impl<K: HashedTypeDef, V: HashedTypeDef> SpaceType for RkyvSpace<K, V> {
    const KIND: SpaceKind = SpaceKind::Rkyv;
    const TYPE_HASHES: &'static [u128] = &[K::TYPE_HASH, V::TYPE_HASH];
}

impl<K, V> StageSpace for RkyvSpace<K, V>
where
    K: KeySource<K> + HashedTypeDef + OverseerKey,
    V: RkyvValue + HashedTypeDef + OverseerValue,
{
    type Options = Placement;

    fn placement(placement: &Placement) -> Option<Placement> {
        Some(placement.clone())
    }

    fn stage(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        Self::stage_as::<Self>(group, name, placement)
    }
}

impl<K, V> RkyvSpace<K, V>
where
    K: KeySource<K> + HashedTypeDef + OverseerKey,
    V: RkyvValue + HashedTypeDef + OverseerValue,
{
    /// Stages the space as `name` in `group`, declared as `S`: this type, or a newtype over it with the same hash
    pub(crate) fn stage_as<S: SpaceType>(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        let raw = RawSpace::open::<S>(group, name, placement)?;
        #[cfg(feature = "overseer")]
        group.register(name, crate::overseer::Registration::rkyv::<K, V>(&raw))?;
        Ok(Self {
            raw,
            _types: PhantomData,
        })
    }
}

impl<K, V> sealed::Sealed for RkyvSpace<K, V> {}

impl<K: KeySource<K>, V: RkyvValue> ReadSpace for RkyvSpace<K, V> {
    type Key = K;
    type Value = TrustedRkyv<V>;
    type ValueRef<'a> = TrustedRkyvRef<'a, V>;
    type Codec = RkyvCodec<V>;

    fn raw(&self) -> &RawSpace {
        &self.raw
    }

    fn decode_value(stored: Slice) -> Result<TrustedRkyv<V>> {
        Ok(TrustedRkyv::new(stored))
    }

    fn decode_ref(stored: &Slice) -> Result<TrustedRkyvRef<'_, V>> {
        Ok(TrustedRkyvRef::new(stored))
    }
}

impl<K: KeySource<K>, V: RkyvValue> WriteSpace for RkyvSpace<K, V> {}

impl<K: BuildKey + KeySource<K> + HashedTypeDef, V: RkyvValue + HashedTypeDef> BuildSpace for RkyvSpace<K, V> {
    type Owned = V;

    fn frozen(raw: RawSpace) -> Self {
        Self {
            raw,
            _types: PhantomData,
        }
    }

    fn owned_value(stored: Slice) -> Result<V> {
        Rkyv::deserialize_untrusted(&stored)
    }

    fn stored_value(value: V) -> Result<Slice> {
        value.try_to_slice()
    }
}
