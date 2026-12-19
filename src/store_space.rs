//! Spaces of values that convert to and from `Slice`.

use std::marker::PhantomData;

use anyhow::Result;
use derive_where::derive_where;
use fjall::Slice;
use migrateable::HashedTypeDef;

use crate::database::{SpaceGroup, StageSpace};
use crate::migration::{BuildKey, BuildSpace};
use crate::placement::Placement;
use crate::space::{RawSpace, ReadSpace, StoreCodec, WriteSpace, sealed};
use crate::space_type::{SpaceKind, SpaceType};
use crate::{KeySource, OverseerKey, OverseerStoreValue};

/// Space of `K` keys and `V` values that convert to and from `Slice`
#[derive_where(Clone)]
pub struct StoreSpace<K, V> {
    raw: RawSpace,
    _types: PhantomData<fn() -> (K, V)>,
}

impl<K: HashedTypeDef, V: HashedTypeDef> SpaceType for StoreSpace<K, V> {
    const KIND: SpaceKind = SpaceKind::Store;
    const TYPE_HASHES: &'static [u128] = &[K::TYPE_HASH, V::TYPE_HASH];
}

impl<K, V, M: 'static> StageSpace<M> for StoreSpace<K, V>
where
    K: KeySource<K> + HashedTypeDef + OverseerKey,
    V: TryFrom<Slice, Error: Into<anyhow::Error>>
        + TryInto<Slice, Error: Into<anyhow::Error>>
        + HashedTypeDef
        + OverseerStoreValue<M>,
{
    type Options = Placement;

    fn placement(placement: &Placement) -> Option<Placement> {
        Some(placement.clone())
    }

    fn stage(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        let raw = RawSpace::open::<Self>(group, name, placement)?;
        #[cfg(feature = "overseer")]
        group.register(name, crate::overseer::Registration::store::<K, V, M>(&raw))?;
        Ok(Self {
            raw,
            _types: PhantomData,
        })
    }
}

impl<K, V> sealed::Sealed for StoreSpace<K, V> {}

impl<K: KeySource<K>, V: TryFrom<Slice, Error: Into<anyhow::Error>>> ReadSpace for StoreSpace<K, V> {
    type Key = K;
    type Value = V;
    type ValueRef<'a> = V;
    type Codec = StoreCodec<V>;

    fn raw(&self) -> &RawSpace {
        &self.raw
    }

    fn decode_value(stored: Slice) -> Result<V> {
        V::try_from(stored).map_err(Into::into)
    }

    fn decode_ref(stored: &Slice) -> Result<V> {
        Self::decode_value(stored.clone())
    }
}

impl<K: KeySource<K>, V: TryFrom<Slice, Error: Into<anyhow::Error>>> WriteSpace for StoreSpace<K, V> {}

impl<K, V> BuildSpace for StoreSpace<K, V>
where
    K: BuildKey + KeySource<K> + HashedTypeDef,
    V: TryFrom<Slice, Error: Into<anyhow::Error>> + TryInto<Slice, Error: Into<anyhow::Error>> + HashedTypeDef,
{
    type Owned = V;

    fn frozen(raw: RawSpace) -> Self {
        Self {
            raw,
            _types: PhantomData,
        }
    }

    fn owned_value(stored: Slice) -> Result<V> {
        Self::decode_value(stored)
    }

    fn stored_value(value: V) -> Result<Slice> {
        value.try_into().map_err(Into::into)
    }
}
