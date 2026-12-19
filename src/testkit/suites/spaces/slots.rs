//! Slots and flags: every method, the update family against the grid's on an `RkyvSpace<(), V>`, their hashes, and a
//! store written through `RkyvSpace<(), V>` opened declaring them

use anyhow::{Result, anyhow};
use easy_rkyv::{TrustedRkyv, TrustedRkyvImpl};
use kerros::prelude::*;
use kerros::testkit::TempStore;
use kerros::testkit::world::{Solo, TagV1, dedicated};
use kerros::{Database, Flag, NoTx, OptimisticWriteTx, ReturnType, RkyvSpace, Slot, SpaceGroup, SpaceType};

fn tag(label: &str) -> TagV1 {
    TagV1 {
        label: label.to_owned(),
    }
}

#[derive(SpaceGroup)]
struct Singles {
    settings: Slot<TagV1>,
    seen: Flag,
    #[space(options = dedicated())]
    apart: Slot<TagV1>,
    #[space(options = dedicated())]
    apart_seen: Flag,
}

#[test]
fn a_slot_is_set_read_replaced_taken_and_cleared() -> Result<()> {
    TempStore::new()?.with::<Solo<Singles>, _>(|database| {
        let settings = &database.test.settings;
        let mut tx = database.write_tx()?;
        assert!(!settings.is_set(&tx)?);
        assert!(settings.get(&tx)?.is_none() && settings.read(&tx)?.is_none() && settings.take(&mut tx)?.is_none());
        settings.clear(&mut tx);

        settings.set(&mut tx, tag("first"))?;
        assert!(settings.is_set(&tx)?);
        assert_eq!(settings.get(&tx)?.map(|value| value.deserialize()).transpose()?, Some(tag("first")));
        settings.set(&mut tx, tag("second"))?;
        assert_eq!(settings.read(&tx)?, Some(tag("second")), "a set replaces the value");
        tx.commit()??;
        assert_eq!(settings.read(&NoTx)?, Some(tag("second")), "and commits like any write");

        let mut tx = database.write_tx()?;
        assert_eq!(settings.take(&mut tx)?.map(|value| value.deserialize()).transpose()?, Some(tag("second")));
        assert!(!settings.is_set(&tx)? && settings.take(&mut tx)?.is_none(), "a take clears it");
        settings.set(&mut tx, tag("third"))?;
        settings.clear(&mut tx);
        assert!(!settings.is_set(&tx)?);
        tx.commit()??;
        assert!(!settings.is_set(&NoTx)?);
        Ok(())
    })
}

#[test]
fn a_flag_is_set_taken_and_cleared() -> Result<()> {
    TempStore::new()?.with::<Solo<Singles>, _>(|database| {
        let seen = &database.test.seen;
        let mut tx = database.write_tx()?;
        assert!(!seen.is_set(&tx)? && !seen.take(&mut tx)?);
        seen.clear(&mut tx);
        seen.set(&mut tx)?;
        seen.set(&mut tx)?;
        assert!(seen.is_set(&tx)?);
        tx.commit()??;
        assert!(seen.is_set(&NoTx)?);

        let mut tx = database.write_tx()?;
        assert!(seen.take(&mut tx)?, "a take of a set flag says so");
        assert!(!seen.is_set(&tx)? && !seen.take(&mut tx)?, "and clears it");
        seen.set(&mut tx)?;
        seen.clear(&mut tx);
        assert!(!seen.is_set(&tx)?);
        tx.commit()??;
        assert!(!seen.is_set(&NoTx)?);
        Ok(())
    })
}

#[test]
fn a_slot_or_a_flag_in_a_keyspace_of_its_own_refuses_a_set_and_reads_as_unset() -> Result<()> {
    TempStore::new()?.with::<Solo<Singles>, _>(|database| {
        let (apart, apart_seen) = (&database.test.apart, &database.test.apart_seen);
        let mut tx = database.write_tx()?;
        assert!(apart.set(&mut tx, tag("apart")).is_err());
        assert!(apart.update_or_insert(&mut tx, |_| None::<TagV1>, Some(tag("apart")), ReturnType::NewValue).is_err());
        assert!(apart_seen.set(&mut tx).is_err());
        assert!(!apart.is_set(&tx)? && apart.read(&tx)?.is_none() && apart.take(&mut tx)?.is_none());
        assert!(!apart_seen.is_set(&tx)? && !apart_seen.take(&mut tx)?);
        apart.clear(&mut tx);
        apart_seen.clear(&mut tx);
        tx.commit()??;
        Ok(())
    })
}

#[derive(SpaceGroup)]
struct Counters {
    slot: Slot<u64>,
    grid: RkyvSpace<(), u64>,
}

type Ran = Result<Option<TrustedRkyv<u64>>>;

/// One update, as a slot's method and as the grid's with the key `()`
struct Case {
    name: &'static str,
    slot: fn(&Slot<u64>, &mut OptimisticWriteTx) -> Ran,
    grid: fn(&RkyvSpace<(), u64>, &mut OptimisticWriteTx) -> Ran,
}

fn refused() -> anyhow::Error {
    anyhow!("refused")
}

/// Every update of the family, each with what it stores for a set and an unset value, and each that can fail failing
fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "update to a value, returning the old",
            slot: |slot, tx| slot.update(tx, Some(7u64), ReturnType::OldValue),
            grid: |grid, tx| grid.update(tx, (), Some(7u64), ReturnType::OldValue),
        },
        Case {
            name: "update to nothing, returning the new",
            slot: |slot, tx| slot.update(tx, None::<u64>, ReturnType::NewValue),
            grid: |grid, tx| grid.update(tx, (), None::<u64>, ReturnType::NewValue),
        },
        Case {
            name: "update_with",
            slot: |slot, tx| slot.update_with(tx, |old| Some(old.to_native() + 1), ReturnType::NewValue),
            grid: |grid, tx| grid.update_with(tx, (), |old| Some(old.to_native() + 1), ReturnType::NewValue),
        },
        Case {
            name: "update_with to nothing",
            slot: |slot, tx| slot.update_with(tx, |_| None::<u64>, ReturnType::OldValue),
            grid: |grid, tx| grid.update_with(tx, (), |_| None::<u64>, ReturnType::OldValue),
        },
        Case {
            name: "try_update_with",
            slot: |slot, tx| slot.try_update_with(tx, |old| Ok(Some(old.to_native() * 2)), ReturnType::OldValue),
            grid: |grid, tx| grid.try_update_with(tx, (), |old| Ok(Some(old.to_native() * 2)), ReturnType::OldValue),
        },
        Case {
            name: "try_update_with failing",
            slot: |slot, tx| slot.try_update_with(tx, |_| Err::<Option<u64>, _>(refused()), ReturnType::OldValue),
            grid: |grid, tx| grid.try_update_with(tx, (), |_| Err::<Option<u64>, _>(refused()), ReturnType::OldValue),
        },
        Case {
            name: "update_or_insert",
            slot: |slot, tx| slot.update_or_insert(tx, |old| Some(old.to_native() + 1), Some(1u64), ReturnType::NewValue),
            grid: |grid, tx| grid.update_or_insert(tx, (), |old| Some(old.to_native() + 1), Some(1u64), ReturnType::NewValue),
        },
        Case {
            name: "update_or_insert of nothing",
            slot: |slot, tx| slot.update_or_insert(tx, |_| None::<u64>, None::<u64>, ReturnType::OldValue),
            grid: |grid, tx| grid.update_or_insert(tx, (), |_| None::<u64>, None::<u64>, ReturnType::OldValue),
        },
        Case {
            name: "update_or_insert_with",
            slot: |slot, tx| slot.update_or_insert_with(tx, |old| Some(old.to_native() + 1), || Some(1u64), ReturnType::OldValue),
            grid: |grid, tx| {
                grid.update_or_insert_with(tx, (), |old| Some(old.to_native() + 1), || Some(1u64), ReturnType::OldValue)
            },
        },
        Case {
            name: "try_update_or_insert",
            slot: |slot, tx| slot.try_update_or_insert(tx, |old| Ok(Some(old.to_native() + 1)), Some(1u64), ReturnType::NewValue),
            grid: |grid, tx| {
                grid.try_update_or_insert(tx, (), |old| Ok(Some(old.to_native() + 1)), Some(1u64), ReturnType::NewValue)
            },
        },
        Case {
            name: "try_update_or_insert failing",
            slot: |slot, tx| {
                slot.try_update_or_insert(tx, |_| Err::<Option<u64>, _>(refused()), Some(1u64), ReturnType::NewValue)
            },
            grid: |grid, tx| {
                grid.try_update_or_insert(tx, (), |_| Err::<Option<u64>, _>(refused()), Some(1u64), ReturnType::NewValue)
            },
        },
        Case {
            name: "try_update_or_insert_with",
            slot: |slot, tx| {
                slot.try_update_or_insert_with(tx, |old| Ok(Some(old.to_native() + 1)), || Ok(Some(1u64)), ReturnType::NewValue)
            },
            grid: |grid, tx| {
                grid.try_update_or_insert_with(
                    tx,
                    (),
                    |old| Ok(Some(old.to_native() + 1)),
                    || Ok(Some(1u64)),
                    ReturnType::NewValue,
                )
            },
        },
        Case {
            name: "try_update_or_insert_with failing to insert",
            slot: |slot, tx| {
                slot.try_update_or_insert_with(tx, |_| Ok(None::<u64>), || Err::<Option<u64>, _>(refused()), ReturnType::OldValue)
            },
            grid: |grid, tx| {
                grid.try_update_or_insert_with(
                    tx,
                    (),
                    |_| Ok(None::<u64>),
                    || Err::<Option<u64>, _>(refused()),
                    ReturnType::OldValue,
                )
            },
        },
        Case {
            name: "update_fetch",
            slot: |slot, tx| slot.update_fetch(tx, |old| Some(old.map_or(1, |old| old.to_native() + 1))),
            grid: |grid, tx| grid.update_fetch(tx, (), |old| Some(old.map_or(1, |old| old.to_native() + 1))),
        },
        Case {
            name: "update_fetch to nothing",
            slot: |slot, tx| slot.update_fetch(tx, |_| None::<u64>),
            grid: |grid, tx| grid.update_fetch(tx, (), |_| None::<u64>),
        },
        Case {
            name: "fetch_update",
            slot: |slot, tx| slot.fetch_update(tx, |old| Some(old.map_or(1, |old| old.to_native() + 1))),
            grid: |grid, tx| grid.fetch_update(tx, (), |old| Some(old.map_or(1, |old| old.to_native() + 1))),
        },
        Case {
            name: "try_update_fetch",
            slot: |slot, tx| slot.try_update_fetch(tx, |old| Ok(old.map(|old| old.to_native() + 1))),
            grid: |grid, tx| grid.try_update_fetch(tx, (), |old| Ok(old.map(|old| old.to_native() + 1))),
        },
        Case {
            name: "try_update_fetch failing",
            slot: |slot, tx| slot.try_update_fetch(tx, |_| Err::<Option<u64>, _>(refused())),
            grid: |grid, tx| grid.try_update_fetch(tx, (), |_| Err::<Option<u64>, _>(refused())),
        },
        Case {
            name: "try_fetch_update",
            slot: |slot, tx| slot.try_fetch_update(tx, |old| Ok(Some(old.map_or(1, |old| old.to_native() * 3)))),
            grid: |grid, tx| grid.try_fetch_update(tx, (), |old| Ok(Some(old.map_or(1, |old| old.to_native() * 3)))),
        },
        Case {
            name: "try_fetch_update failing",
            slot: |slot, tx| slot.try_fetch_update(tx, |_| Err::<Option<u64>, _>(refused())),
            grid: |grid, tx| grid.try_fetch_update(tx, (), |_| Err::<Option<u64>, _>(refused())),
        },
    ]
}

/// What an update returned and the value it left, or its error
fn outcome(ran: Ran, left: Result<Option<u64>>) -> String {
    let returned = ran.and_then(|value| value.map(|value| value.deserialize()).transpose());
    format!(
        "{:?}, leaving {:?}",
        returned.map_err(|error| format!("{error:#}")),
        left.map_err(|error| format!("{error:#}"))
    )
}

/// Runs `case` from `start` on the slot and on the grid, each in a transaction of its own, which is dropped
fn run(database: &Database<Solo<Counters>>, case: &Case, start: Option<u64>) -> Result<(String, String)> {
    let (slot, grid) = (&database.test.slot, &database.test.grid);
    let mut tx = database.write_tx()?;
    if let Some(start) = start {
        slot.set(&mut tx, start)?;
    }
    let ran = (case.slot)(slot, &mut tx);
    let on_slot = outcome(ran, slot.read(&tx));

    let mut tx = database.write_tx()?;
    if let Some(start) = start {
        grid.insert(&mut tx, (), start)?;
    }
    let ran = (case.grid)(grid, &mut tx);
    let on_grid = outcome(ran, grid.get(&tx, ()).and_then(|value| value.map(|value| value.deserialize()).transpose()));
    Ok((on_slot, on_grid))
}

#[test]
fn every_update_of_a_slot_does_what_the_grid_s_does_on_its_one_row() -> Result<()> {
    TempStore::new()?.with::<Solo<Counters>, _>(|database| {
        for case in cases() {
            for start in [None, Some(5)] {
                let (on_slot, on_grid) = run(database, &case, start)?;
                assert_eq!(on_slot, on_grid, "{} from {start:?}", case.name);
            }
        }
        Ok(())
    })
}

#[test]
fn a_slot_and_a_flag_hash_as_the_rkyv_space_they_wrap() {
    assert_eq!(Slot::<TagV1>::HASH, RkyvSpace::<(), TagV1>::HASH);
    assert_eq!(Slot::<u64>::HASH, RkyvSpace::<(), u64>::HASH);
    assert_eq!(Flag::HASH, RkyvSpace::<(), ()>::HASH);
    assert_eq!((Slot::<TagV1>::KIND, Flag::KIND), (RkyvSpace::<(), TagV1>::KIND, RkyvSpace::<(), ()>::KIND));
    assert_ne!(Slot::<u64>::HASH, Slot::<u32>::HASH, "the value's type is hashed");
    assert_ne!(Slot::<u64>::HASH, RkyvSpace::<u8, u64>::HASH, "and the key's");
}

#[derive(SpaceGroup)]
struct AsGrid {
    settings: RkyvSpace<(), TagV1>,
    seen: RkyvSpace<(), ()>,
}

#[derive(SpaceGroup)]
struct AsSlots {
    settings: Slot<TagV1>,
    seen: Flag,
}

#[test]
fn a_store_written_through_the_grid_opens_declaring_slots_with_nothing_to_migrate() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<AsGrid>, _>(|database| {
        let mut tx = database.write_tx()?;
        database.test.settings.insert(&mut tx, (), tag("kept"))?;
        database.test.seen.insert(&mut tx, (), ())?;
        tx.commit()??;
        Ok(())
    })?;
    let before = store.raw()?.meta()?;

    store.with::<Solo<AsSlots>, _>(|database| {
        assert_eq!(database.test.settings.read(&NoTx)?, Some(tag("kept")));
        assert!(database.test.seen.is_set(&NoTx)?);
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    assert_eq!(after.spaces, before.spaces, "every entry is kept as it was, its type's name too");
    assert!(after.last_migration.is_none() && after.rebuilds.is_empty(), "nothing ran or is owed");
    assert_eq!(after.spaces["test/settings"].type_name, "RkyvSpace<(), TagV1>");

    store.with::<Solo<AsGrid>, _>(|database| {
        assert_eq!(database.test.settings.get(&NoTx, ())?.map(|value| value.deserialize()).transpose()?, Some(tag("kept")));
        Ok(())
    })
}
