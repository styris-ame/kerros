//! The `rebuild/` records: listed by `pending_rebuilds`, cleared through a transaction, and kept exactly as long as a
//! declared space still waits for them
//!
//! A record no space needs any more goes in the write that drops the last space naming its derivation, so an app never
//! refuses to start over a derivation it no longer registers.

#![allow(dead_code, reason = "most groups are only opened, to see what the open does with them")]

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::world::Solo;
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening};
use kerros::{NoTx, PersistMode, SpaceGroup};

use super::{CONTACTS, CacheV1, INDEXED, IndexV1, IndexV2, Rows32, WithEmails, owed, released, row, start_rebuilds};

#[derive(SpaceGroup)]
struct Plain {
    notes: Rows32,
}

#[derive(SpaceGroup)]
struct Indexed {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    index: Rows32,
}

#[derive(SpaceGroup)]
struct PlainIndex {
    notes: Rows32,
    index: Rows32,
}

/// Two spaces of one derivation
#[derive(SpaceGroup)]
struct TwoIndexes {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    index: Rows32,
    #[space(derived_by = IndexV1)]
    second: Rows32,
}

/// Spaces of three derivations, declared out of their names' order
#[derive(SpaceGroup)]
struct ThreeDerivations {
    notes: Rows32,
    #[space(derived_by = IndexV2)]
    b: Rows32,
    #[space(derived_by = CacheV1)]
    cache: Rows32,
    #[space(derived_by = IndexV1)]
    a: Rows32,
    #[space(derived_by = IndexV2)]
    c: Rows32,
}

/// [`ThreeDerivations`] without `cache`, `a` and `b`
#[derive(SpaceGroup)]
struct OnlyC {
    notes: Rows32,
    #[space(derived_by = IndexV2)]
    c: Rows32,
}

#[test]
fn pending_rebuilds_lists_each_derivation_owed_once_in_order() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<ThreeDerivations>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1", "IndexV2"]);
        Ok(())
    })?;
    assert_eq!(owed(&store)?, ["CacheV1", "IndexV1", "IndexV2"]);
    store.with::<Solo<ThreeDerivations>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1", "IndexV2"], "an open owes them until they're cleared");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_rebuild_cleared_in_a_transaction_stays_owed_until_it_commits_and_is_gone_for_good_after() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<ThreeDerivations>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.clear_pending_rebuild(&mut tx, "IndexV1");
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1", "IndexV2"], "nothing is cleared before the commit");
        drop(tx);
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1", "IndexV2"], "nor by a transaction dropped");

        let mut tx = db.write_tx()?;
        db.clear_pending_rebuild(&mut tx, "IndexV1");
        db.test.a.insert(&mut tx, 1, row("rebuilt"))?;
        let snapshot = db.read_tx();
        tx.commit()??;
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV2"]);
        let _: () = assert!(!db.test.a.contains_key(&snapshot, 1)?, "a snapshot from before sees neither");
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    assert_eq!(owed(&store)?, ["CacheV1", "IndexV2"]);
    store.with::<Solo<ThreeDerivations>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV2"], "an open as before queues nothing again");
        let _: () = assert!(db.test.a.contains_key(&NoTx, 1)?);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn clearing_a_rebuild_nothing_owes_changes_nothing() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|_| Ok(()))?;
    let before = store.dump()?;
    store.with::<Solo<Indexed>, _>(|db| {
        let mut tx = db.write_tx()?;
        for derivation in ["Ghost", "", "indexv1", "IndexV1 ", "rebuild/IndexV1"] {
            db.clear_pending_rebuild(&mut tx, derivation);
        }
        tx.commit()??;
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "only its own name clears a rebuild");
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    assert_eq!(store.dump()?, before);
    Ok(())
}

#[test]
fn every_clone_of_a_database_lists_the_same_rebuilds_and_any_clears_them() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Solo<ThreeDerivations>>()?;
    let clone = db.clone();
    assert_eq!(clone.pending_rebuilds()?, db.pending_rebuilds()?);
    let mut tx = clone.handle().write_tx()?;
    db.clear_pending_rebuild(&mut tx, "CacheV1");
    tx.commit()??;
    assert_eq!(clone.pending_rebuilds()?, ["IndexV1", "IndexV2"]);
    assert_eq!(db.pending_rebuilds()?, ["IndexV1", "IndexV2"]);
    Ok(())
}

#[test]
fn a_derived_field_taken_out_queues_nothing() -> Result<()> {
    // Its derivation's rebuild started, so taking out one of its spaces queues nothing for the other
    let store = TempStore::new()?;
    store.with::<Solo<TwoIndexes>, _>(|db| {
        let mut tx = db.write_tx()?;
        for number in 0..3u32 {
            db.test.index.insert(&mut tx, number, row("index"))?;
            db.test.second.insert(&mut tx, number, row("second"))?;
        }
        tx.commit()??;
        start_rebuilds(db).map(drop)
    })?;
    let second = store.raw()?.meta()?.spaces["test/second"].clone();
    store.with::<Solo<Indexed>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "whatever the derivation still writes elsewhere is unaffected");
        let _: () = assert_eq!(db.test.index.len(&NoTx)?, 3, "the space still declared keeps its rows");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert!(!meta.spaces.contains_key("test/second"));
    assert!(store.raw()?.rows_under("shared", &second.id.to_be_bytes())?.is_empty());
    assert_none("the audit", &store.audit()?);

    // Its rebuild still owed, it stays owed for the space that still waits for it
    let store = TempStore::new()?;
    drop(store.open::<Solo<TwoIndexes>>()?);
    store.with::<Solo<Indexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "`index` still waits for it");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn the_last_space_of_a_derivation_dropped_takes_its_rebuild_and_one_still_named_keeps_it() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<ThreeDerivations>>()?);
    assert_eq!(owed(&store)?, ["CacheV1", "IndexV1", "IndexV2"]);
    store.with::<Solo<OnlyC>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV2"], "`c` still waits for IndexV2, and nothing for the others");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.rebuilds.iter().collect::<Vec<_>>(), ["IndexV2"]);
    assert_eq!(meta.spaces.keys().filter(|name| name.starts_with("test/")).collect::<Vec<_>>(), ["test/c", "test/notes"]);
    assert_none("the audit", &store.audit()?);

    store.with::<Solo<Plain>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "the last space of IndexV2 took its rebuild too");
        Ok(())
    })?;
    assert!(owed(&store)?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn the_last_space_of_a_derivation_turned_plain_takes_its_rebuild_with_it() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Indexed>>()?);
    store.with::<Solo<PlainIndex>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "no derived space waits for it");
        Ok(())
    })?;
    assert!(owed(&store)?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_rebuild_record_no_space_names_is_dropped_by_the_next_open() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|db| start_rebuilds(db).map(drop))?;
    store.raw()?.insert("meta", b"rebuild/RetiredV1", &[])?;
    assert!(!store.audit()?.is_empty(), "the audit sees a record nothing needs");
    store.with::<Solo<Indexed>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "an app that no longer registers it still starts");
        Ok(())
    })?;
    assert!(owed(&store)?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn rebuilds_owed_survive_the_migrations_an_open_runs() -> Result<()> {
    let store = released(false)?;
    store.with::<WithEmails, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1"]);
        let _: () = assert_eq!(db.contacts.contacts.len(&NoTx)?, CONTACTS as usize);
        let _: () = assert_eq!(db.contacts.index.len(&NoTx)?, INDEXED as usize, "a migration elsewhere empties nothing");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);

    let store = released(true)?;
    store.with::<WithEmails, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "and queue none");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn rebuilds_owed_survive_a_migration_cut_short_anywhere() -> Result<()> {
    let points = [
        CrashPoint::BackedUp,
        CrashPoint::BackupRecorded,
        CrashPoint::Described,
        CrashPoint::Reserving,
        CrashPoint::Reserved,
        CrashPoint::Built,
        CrashPoint::MigrationCommitted,
        CrashPoint::MigrationSynced,
        CrashPoint::MigrationFreed,
    ];
    for point in points {
        let store = released(false)?;
        store.crash(opening::<WithEmails>, point, 1)?;
        assert_eq!(owed(&store)?, ["CacheV1", "IndexV1"], "{point:?}");
        store.with::<WithEmails, _>(|db| {
            assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1"], "{point:?}");
            let _: () = assert_eq!(db.contacts.contacts.len(&NoTx)?, CONTACTS as usize, "{point:?}");
            Ok(())
        })?;
        assert_none("the audit", &store.audit()?);
    }
    Ok(())
}
