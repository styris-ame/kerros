//! Slots and flags through every migration wrapper, and a singleton kept under a one-byte key moved into a slot

use anyhow::Result;
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::run_migration;
use kerros::testkit::world::TagV1;
use kerros::{Add, Change, Collision, Discard, Flag, Migration, NoTx, Read, Remove, Rename, RkyvSpace, Slot};

use super::*;

/// A slot and a flag through every wrapper: the counter read, the revision widened, the flag moved, a slot dropped and
/// one renamed, and the total built from a read of the counter and the old revision by key
#[derive(Migration)]
#[migration(group = contacts)]
pub struct EveryWrapper {
    counter: Read<Slot<u64>>,
    #[migration(via = From)]
    revision: Change<Slot<u32>, Slot<u64>>,
    marked: Remove<Flag>,
    seen: Add<Flag>,
    total: Add<Slot<u64>>,
    stale: Discard<Slot<String>>,
    #[migration(to = "theme")]
    colour: Rename<Slot<String>>,
}

impl Migration for EveryWrapper {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            seen: old.marked.copy(),
            total: old.counter.map(|(), counter| {
                let revision = old.revision.get(&NoTx, ())?.map_or(Ok(0), |revision| revision.deserialize())?;
                Ok(counter + u64::from(revision))
            }),
        }
    }
}

#[test]
fn every_wrapper_takes_a_slot_and_a_flag() -> Result<()> {
    let migrated = run_migration::<EveryWrapper>()?
        .seed::<Slot<u64>>("contacts/counter", [((), 5)])?
        .seed::<Slot<u32>>("contacts/revision", [((), 3)])?
        .seed::<Flag>("contacts/marked", [((), ())])?
        .seed::<Slot<String>>("contacts/stale", [((), "stale".to_owned())])?
        .seed::<Slot<String>>("contacts/colour", [((), "blue".to_owned())])?
        .run()?;
    let mut spaces = migrated.spaces();
    spaces.sort_unstable();
    assert_eq!(spaces, ["contacts/counter", "contacts/revision", "contacts/seen", "contacts/theme", "contacts/total"]);
    migrated.assert_rows::<Slot<u64>>("contacts/counter", [((), 5)])?;
    migrated.assert_rows::<Slot<u64>>("contacts/revision", [((), 3)])?;
    migrated.assert_rows::<Flag>("contacts/seen", [((), ())])?;
    migrated.assert_rows::<Slot<u64>>("contacts/total", [((), 8)])?;
    migrated.assert_rows::<Slot<String>>("contacts/theme", [((), "blue".to_owned())])?;
    audited(&migrated)?;

    let migrated = run_migration::<EveryWrapper>()?
        .seed::<Slot<u64>>("contacts/counter", [])?
        .seed::<Slot<u32>>("contacts/revision", [])?
        .seed::<Flag>("contacts/marked", [])?
        .run()?;
    for unset in ["contacts/counter", "contacts/revision", "contacts/total"] {
        migrated.assert_rows::<Slot<u64>>(unset, [])?;
    }
    migrated.assert_rows::<Flag>("contacts/seen", [])?;
    audited(&migrated)
}

/// A tag kept as the one row of a space keyed by one byte, moved into a slot
#[derive(Migration)]
#[migration(group = contacts)]
pub struct MetaSlot {
    meta: Change<RkyvSpace<[u8; 1], TagV1>, Slot<TagV1>>,
}

impl Migration for MetaSlot {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            meta: old.meta.rekey(|_, meta| Ok(((), meta))).on_collision(Collision::Fail),
        }
    }
}

fn tag(label: &str) -> TagV1 {
    TagV1 {
        label: label.to_owned(),
    }
}

#[test]
fn a_singleton_under_a_one_byte_key_moves_into_a_slot_and_a_second_row_fails_naming_it() -> Result<()> {
    let migrated =
        run_migration::<MetaSlot>()?.seed::<RkyvSpace<[u8; 1], TagV1>>("contacts/meta", [([0], tag("meta"))])?.run()?;
    migrated.assert_rows::<Slot<TagV1>>("contacts/meta", [((), tag("meta"))])?;
    audited(&migrated)?;

    let migrated = run_migration::<MetaSlot>()?.seed::<RkyvSpace<[u8; 1], TagV1>>("contacts/meta", [])?.run()?;
    migrated.assert_rows::<Slot<TagV1>>("contacts/meta", [])?;
    audited(&migrated)?;

    let failed = run_migration::<MetaSlot>()?
        .seed::<RkyvSpace<[u8; 1], TagV1>>("contacts/meta", [([0], tag("meta")), ([1], tag("stray"))])?
        .failure()?;
    assert_eq!(
        failed.error,
        "migration `MetaSlot`, building `contacts/meta` from `contacts/meta`, at the key 01: `contacts/meta` already has \
         the key (empty), and its rule is `Collision::Fail`"
    );
    assert_thrown_away(&failed)
}
