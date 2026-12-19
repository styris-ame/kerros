//! Spaces mapping keys to keys of another space.

use std::marker::PhantomData;

use anyhow::Result;
use derive_where::derive_where;
use fjall::Slice;
use migrateable::HashedTypeDef;

use crate::database::{SpaceGroup, StageSpace};
use crate::migration::{BuildKey, BuildSpace};
use crate::placement::Placement;
use crate::space::{AliasCodec, RawSpace, ReadSpace, WriteSpace, sealed};
use crate::space_type::{SpaceKind, SpaceType};
use crate::{KeySource, OverseerKey, SpaceKey, SpaceKeyRef};

/// Space mapping `K` keys to `V` keys of another space
#[derive_where(Clone)]
pub struct AliasSpace<K, V> {
    raw: RawSpace,
    _types: PhantomData<fn() -> (K, V)>,
}

impl<K: HashedTypeDef, V: HashedTypeDef> SpaceType for AliasSpace<K, V> {
    const KIND: SpaceKind = SpaceKind::Alias;
    const TYPE_HASHES: &'static [u128] = &[K::TYPE_HASH, V::TYPE_HASH];
}

impl<K, V> StageSpace for AliasSpace<K, V>
where
    K: KeySource<K> + HashedTypeDef + OverseerKey,
    V: KeySource<V> + HashedTypeDef + OverseerKey,
{
    type Options = Placement;

    fn placement(placement: &Placement) -> Option<Placement> {
        Some(placement.clone())
    }

    fn stage(group: &mut SpaceGroup, name: &str, placement: Placement) -> Result<Self> {
        let raw = RawSpace::open::<Self>(group, name, placement)?;
        #[cfg(feature = "overseer")]
        group.register(name, crate::overseer::Registration::alias::<K, V>(&raw))?;
        Ok(Self {
            raw,
            _types: PhantomData,
        })
    }
}

impl<K, V> sealed::Sealed for AliasSpace<K, V> {}

impl<K: KeySource<K>, V: KeySource<V>> ReadSpace for AliasSpace<K, V> {
    type Key = K;
    type Value = SpaceKey<V>;
    type ValueRef<'a> = SpaceKeyRef<'a, V>;
    type Codec = AliasCodec<V>;

    fn raw(&self) -> &RawSpace {
        &self.raw
    }

    fn decode_value(stored: Slice) -> Result<SpaceKey<V>> {
        Ok(SpaceKey::new(stored))
    }

    fn decode_ref(stored: &Slice) -> Result<SpaceKeyRef<'_, V>> {
        Ok(SpaceKeyRef::stored(stored, 0))
    }
}

impl<K: KeySource<K>, V: KeySource<V>> WriteSpace for AliasSpace<K, V> {}

impl<K, V> BuildSpace for AliasSpace<K, V>
where
    K: BuildKey + KeySource<K> + HashedTypeDef,
    V: BuildKey + KeySource<V> + HashedTypeDef,
{
    type Owned = V;

    fn frozen(raw: RawSpace) -> Self {
        Self {
            raw,
            _types: PhantomData,
        }
    }

    fn owned_value(stored: Slice) -> Result<V> {
        V::owned_key(&stored)
    }

    fn stored_value(value: V) -> Result<Slice> {
        value.stored_key()
    }
}
