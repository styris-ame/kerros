//! Derived spaces through crashes: what an open empties, creates or drops lands in one write with the rebuilds it queues
//! or drops, and a rebuild is owed until the transaction that starts it commits
//!
//! Each crash is a real abort in a child, at every point around that write. A release that also runs a migration puts
//! a point before it, so a crash there has to leave neither, and every later one both.

#![allow(dead_code, reason = "some groups are only opened, to see what the open does with them")]

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::store::MetaRecords;
use kerros::testkit::world::{AddEmails, ContactKeyV1, ContactV2, dedicated};
use kerros::testkit::{CrashPoint, TempStore, assert_none, die_creating_a_store, opening};
use kerros::{NoTx, PersistMode, RkyvSpace, Schema, SpaceGroup};

use super::{CONTACTS, CacheV1, INDEXED, IndexV1, Released, Rows32, owed, released, row, rows_under};

/// Every point an open reaches around the write that records what staging worked out, the first before it
const AROUND_STAGING: [CrashPoint; 5] = [
    CrashPoint::MigrationFreed,
    CrashPoint::Staged,
    CrashPoint::Unrecorded,
    CrashPoint::TreesDropped,
    CrashPoint::Swept,
];

/// [`super::Contacts`] after `AddEmails`, with both of IndexV1's spaces stored as another type
#[derive(SpaceGroup)]
struct ContactsRetyped {
    contacts: RkyvSpace<ContactKeyV1, ContactV2>,
    #[space(derived_by = IndexV1)]
    index: RkyvSpace<u32, u32>,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_index: RkyvSpace<u32, u32>,
    #[space(derived_by = CacheV1)]
    cache: Rows32,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct Retyped {
    contacts: ContactsRetyped,
}

/// [`super::Contacts`] after `AddEmails`, with `index` renamed to `lookup`
#[derive(SpaceGroup)]
struct ContactsRelabelled {
    contacts: RkyvSpace<ContactKeyV1, ContactV2>,
    #[space(derived_by = IndexV1)]
    lookup: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_index: Rows32,
    #[space(derived_by = CacheV1)]
    cache: Rows32,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct Relabelled {
    contacts: ContactsRelabelled,
}

/// [`super::Contacts`] after `AddEmails`, with `cache`, the only space of CacheV1, taken out
#[derive(SpaceGroup)]
struct ContactsUncached {
    contacts: RkyvSpace<ContactKeyV1, ContactV2>,
    #[space(derived_by = IndexV1)]
    index: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_index: Rows32,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct Uncached {
    contacts: ContactsUncached,
}

fn migrated(contacts: &RkyvSpace<ContactKeyV1, ContactV2>) -> Result<()> {
    assert_eq!(contacts.len(&NoTx)?, CONTACTS as usize, "the migration beside it carried every contact");
    Ok(())
}

/// Crashes a fresh [`released`] store at the first hit of each point in turn as it opens as `S`, checking what each
/// crash left with `left`, which says whether the write had landed, and then opens it in full and checks that with
/// `opened`
fn around_staging<S: kerros::Schema>(
    started: bool,
    points: &[CrashPoint],
    left: impl Fn(&MetaRecords, &MetaRecords, &TempStore) -> Result<bool>,
    opened: impl Fn(&kerros::Database<S>) -> Result<()>,
) -> Result<()> {
    for &point in points {
        let store = released(started)?;
        let before = store.raw()?.meta()?;
        store.crash(opening::<S>, point, 1)?;
        let after = store.raw()?.meta()?;
        let landed = left(&before, &after, &store)?;
        assert_eq!(landed, point != CrashPoint::MigrationFreed, "{point:?}: the write lands at once, after the migration");
        store.with::<S, _>(&opened).map_err(|error| error.context(format!("{point:?}")))?;
        assert_none("the audit", &store.audit()?);
    }
    Ok(())
}

#[test]
fn a_type_change_empties_the_space_and_queues_its_rebuild_in_one_write_whatever_dies_first() -> Result<()> {
    around_staging::<Retyped>(
        true,
        &AROUND_STAGING,
        |before, after, store| {
            let (index, own_index) = (&before.spaces["contacts/index"], &before.spaces["contacts/own_index"]);
            let emptied = after.spaces["contacts/index"].id != index.id;
            let own_emptied = after.spaces["contacts/own_index"].id != own_index.id;
            assert_eq!(emptied, own_emptied, "both spaces are emptied in one write");
            assert_eq!(emptied, after.rebuilds.contains("IndexV1"), "and the rebuild is queued in it: {:?}", after.rebuilds);
            assert!(!after.rebuilds.contains("CacheV1"), "a derivation nothing emptied owes nothing");
            if !emptied {
                assert_eq!(rows_under(store, index.id)?, INDEXED as usize, "nothing is emptied before the write");
                assert_eq!(store.raw()?.rows(&own_index.tree)?.len(), INDEXED as usize);
            }
            Ok(emptied)
        },
        |db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
            let _: () = assert!(db.contacts.index.is_empty(&NoTx)? && db.contacts.own_index.is_empty(&NoTx)?);
            let _: () = assert_eq!(db.contacts.cache.len(&NoTx)?, INDEXED as usize);
            migrated(&db.contacts.contacts)
        },
    )?;

    // And once it's open, nothing of the old type is left anywhere, whatever died first
    for point in AROUND_STAGING {
        let store = released(true)?;
        let before = store.raw()?.meta()?;
        store.crash(opening::<Retyped>, point, 1)?;
        drop(store.open::<Retyped>()?);
        assert_eq!(rows_under(&store, before.spaces["contacts/index"].id)?, 0, "{point:?}");
        assert!(!store.raw()?.exists(&before.spaces["contacts/own_index"].tree), "{point:?}");
    }
    Ok(())
}

#[test]
fn a_renamed_derived_field_is_dropped_and_created_in_one_write_whatever_dies_first() -> Result<()> {
    around_staging::<Relabelled>(
        true,
        &AROUND_STAGING,
        |_, after, _| {
            let created = after.spaces.contains_key("contacts/lookup");
            assert_eq!(
                created,
                !after.spaces.contains_key("contacts/index"),
                "the old one goes in the write the new one comes in"
            );
            assert_eq!(created, after.rebuilds.contains("IndexV1"), "and owes its rebuild in it: {:?}", after.rebuilds);
            Ok(created)
        },
        |db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
            let _: () = assert!(db.contacts.lookup.is_empty(&NoTx)?);
            let _: () = assert_eq!(db.contacts.own_index.len(&NoTx)?, INDEXED as usize);
            migrated(&db.contacts.contacts)
        },
    )
}

#[test]
fn the_last_space_of_a_derivation_dropped_takes_its_rebuild_in_the_same_write_whatever_dies_first() -> Result<()> {
    around_staging::<Uncached>(
        false,
        &AROUND_STAGING,
        |_, after, _| {
            let dropped = !after.spaces.contains_key("contacts/cache");
            assert_eq!(dropped, !after.rebuilds.contains("CacheV1"), "the record goes with the space: {:?}", after.rebuilds);
            assert!(after.rebuilds.contains("IndexV1"), "a rebuild other spaces still wait for stays");
            Ok(dropped)
        },
        |db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
            migrated(&db.contacts.contacts)
        },
    )
}

/// The contact an app writes in the transaction that starts its rebuilds, to record them as started
const STARTED: u32 = 1_000;

/// Starts every rebuild owed in a transaction that also records them as started and writes the rebuild's first row,
/// and dies before it commits
fn start_and_die(store: &TempStore) -> Result<()> {
    let db = store.open::<Released>()?;
    let mut tx = db.write_tx()?;
    for derivation in db.pending_rebuilds()? {
        db.clear_pending_rebuild(&mut tx, &derivation);
    }
    let (key, contact) = kerros::testkit::world::contact(STARTED);
    db.contacts.contacts.insert(&mut tx, key, contact)?;
    db.contacts.index.insert(&mut tx, STARTED, row("rebuilt"))?;
    die_creating_a_store()
}

/// [`start_and_die`], with the transaction committed and synced before it dies
fn start_commit_and_die(store: &TempStore) -> Result<()> {
    let db = store.open::<Released>()?;
    let mut tx = db.write_tx()?;
    for derivation in db.pending_rebuilds()? {
        db.clear_pending_rebuild(&mut tx, &derivation);
    }
    let (key, contact) = kerros::testkit::world::contact(STARTED);
    db.contacts.contacts.insert(&mut tx, key, contact)?;
    db.contacts.index.insert(&mut tx, STARTED, row("rebuilt"))?;
    tx.commit()??;
    db.persist(PersistMode::SyncAll)?;
    die_creating_a_store()
}

#[test]
fn a_rebuild_cleared_by_a_transaction_that_never_commits_is_owed_again_on_the_next_open() -> Result<()> {
    let store = released(false)?;
    assert_eq!(owed(&store)?, ["CacheV1", "IndexV1"]);
    store.crash(start_and_die, CrashPoint::Created, 1)?;
    store.with::<Released, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1"], "the clear died with its transaction");
        let started = kerros::testkit::world::ContactKeyV1 {
            id: STARTED,
        };
        let _: () = assert!(!db.contacts.contacts.contains_key(&NoTx, started)?, "and so did the app's own record of it");
        let _: () = assert!(!db.contacts.index.contains_key(&NoTx, STARTED)?);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);

    let store = released(false)?;
    store.crash(start_commit_and_die, CrashPoint::Created, 1)?;
    store.with::<Released, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "committed and synced, the clear stands");
        let started = kerros::testkit::world::ContactKeyV1 {
            id: STARTED,
        };
        let _: () = assert!(db.contacts.contacts.contains_key(&NoTx, started)?, "with the record it was committed beside");
        let _: () = assert!(db.contacts.index.contains_key(&NoTx, STARTED)?);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_rebuild_queued_by_an_open_that_dies_after_its_write_is_owed_on_the_next() -> Result<()> {
    for point in [CrashPoint::Staged, CrashPoint::Unrecorded, CrashPoint::TreesDropped] {
        let store = released(true)?;
        store.crash(opening::<Relabelled>, point, 1)?;
        assert_eq!(owed(&store)?, ["IndexV1"], "{point:?}");
        store.with::<Relabelled, _>(|db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "{point:?}: still owed, since nothing started it");
            Ok(())
        })?;
    }
    Ok(())
}
