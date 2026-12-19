//! Rebuild debt: no derived space is ever left empty, or holding rows its derivation didn't build, with nothing queued
//! to rebuild it, and no `rebuild/` record is ever left that nothing would clear
//!
//! An app rebuilds a derivation when a `rebuild/` record says so, or when its fingerprint is new, as a renamed
//! derivation's is. Anything else has to queue a record, or the space stays as it is for good.

#![allow(dead_code, reason = "most groups are only opened, to see what the open queues")]

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::world::{Solo, chunks, dedicated};
use kerros::testkit::{TempStore, assert_none};
use kerros::{ChunkSize, HeldBlobOptions, HeldBlobSpace, NoTx, PersistMode, SpaceGroup, Variant};

use super::{IndexV1, IndexV2, Rows32, owed, row, start_rebuilds};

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

#[derive(SpaceGroup)]
struct Notes {
    notes: Rows32,
}

#[derive(SpaceGroup)]
struct OwnIndex {
    notes: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    index: Rows32,
}

/// A plain index beside a lookup that IndexV1 rebuilds
#[derive(SpaceGroup)]
struct PlainBesideLookup {
    index: Rows32,
    #[space(derived_by = IndexV1)]
    lookup: Rows32,
}

/// [`PlainBesideLookup`] with the index turned derived too
#[derive(SpaceGroup)]
struct DerivedBesideLookup {
    #[space(derived_by = IndexV1)]
    index: Rows32,
    #[space(derived_by = IndexV1)]
    lookup: Rows32,
}

#[derive(SpaceGroup)]
struct TwoDerivations {
    #[space(derived_by = IndexV1)]
    a: Rows32,
    #[space(derived_by = IndexV2)]
    b: Rows32,
}

/// [`TwoDerivations`] with `a` moved to IndexV2, which already rebuilds `b`
#[derive(SpaceGroup)]
struct OneDerivation {
    #[space(derived_by = IndexV2)]
    a: Rows32,
    #[space(derived_by = IndexV2)]
    b: Rows32,
}

/// [`TwoDerivations`] with `a` moved to IndexV2 and into a tree of its own
#[derive(SpaceGroup)]
struct OneDerivationMoved {
    #[space(derived_by = IndexV2, options = dedicated())]
    a: Rows32,
    #[space(derived_by = IndexV2)]
    b: Rows32,
}

fn held(blobs: Vec<&'static str>) -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: blobs.into_iter().map(Variant::new).collect(),
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
struct Files {
    #[space(derived_by = IndexV1, options = held(vec!["blobs"]))]
    files: HeldBlobSpace<u32, u32, u32>,
}

#[derive(SpaceGroup)]
struct MoreFiles {
    #[space(derived_by = IndexV1, options = held(vec!["blobs", "previews"]))]
    files: HeldBlobSpace<u32, u32, u32>,
}

/// Writes five rows into each `Rows32` space named, through a group `$db.test`, and starts every rebuild owed
macro_rules! filled {
    ($db:expr, $($space:ident),+) => {{
        let db = $db;
        let mut tx = db.write_tx()?;
        for number in 0..5u32 {
            $(db.test.$space.insert(&mut tx, number, row(stringify!($space)))?;)+
        }
        tx.commit()??;
        start_rebuilds(db).map(drop)
    }};
}

#[test]
fn regression_a_derived_space_turned_plain_and_derived_again_before_its_rebuild_ran_owes_it_again() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Indexed>>()?);
    assert_eq!(owed(&store)?, ["IndexV1"], "the new index owes its rebuild, which never starts");
    store.with::<Solo<PlainIndex>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "turned plain, no derived space waits for it");
        Ok(())
    })?;
    store.with::<Solo<Indexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "turned derived again, it's still empty, so it owes it again");
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn regression_a_plain_space_turned_derived_beside_one_its_derivation_rebuilds_owes_it_a_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<PlainBesideLookup>, _>(|db| filled!(db, index, lookup))?;
    assert!(owed(&store)?.is_empty(), "IndexV1 already ran, so its fingerprint won't change");
    store.with::<Solo<DerivedBesideLookup>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "the index holds what other code wrote");
        let _: () = assert_eq!(db.test.index.len(&NoTx)?, 5, "and keeps it until the rebuild replaces it");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn regression_a_space_moved_to_a_derivation_that_already_rebuilds_another_owes_it_a_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<TwoDerivations>, _>(|db| filled!(db, a, b))?;
    store.with::<Solo<OneDerivation>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV2"], "IndexV2 ran before and won't again unless it's told to");
        let _: () = assert_eq!(db.test.a.len(&NoTx)?, 5, "`a` keeps what IndexV1 built until then");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert!(!meta.rebuilds.contains("IndexV1"), "and IndexV1, which no space names now, owes nothing");
    assert_none("the audit", &store.audit()?);

    // Moved into a tree of its own at the same time, it keeps every row there and owes the same
    let store = TempStore::new()?;
    store.with::<Solo<TwoDerivations>, _>(|db| filled!(db, a, b))?;
    store.with::<Solo<OneDerivationMoved>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV2"]);
        let _: () = assert_eq!(db.test.a.len(&NoTx)?, 5);
        Ok(())
    })?;
    let a = &store.raw()?.meta()?.spaces["test/a"];
    assert_eq!((a.tree.clone(), a.derived_by.as_deref()), (format!("space#{}", a.id), Some("IndexV2")));
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn regression_a_derived_space_whose_tree_is_gone_owes_its_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<OwnIndex>, _>(|db| filled!(db, notes, index))?;
    let tree = store.raw()?.meta()?.spaces["test/index"].tree.clone();
    store.raw()?.delete_keyspace(&tree)?;
    store.with::<Solo<OwnIndex>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "it starts empty, so its derivation has to fill it");
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        let _: () = assert_eq!(db.test.notes.len(&NoTx)?, 5);
        Ok(())
    })?;
    assert!(store.raw()?.exists(&tree), "its tree is made again");
    assert_none("the audit", &store.audit()?);

    // Moved into `shared` from a tree that's gone, it has nothing to carry and owes the same
    let store = TempStore::new()?;
    store.with::<Solo<OwnIndex>, _>(|db| filled!(db, notes, index))?;
    let tree = store.raw()?.meta()?.spaces["test/index"].tree.clone();
    store.raw()?.delete_keyspace(&tree)?;
    store.with::<Solo<Indexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn an_open_of_a_store_as_it_is_queues_and_writes_nothing_while_a_rebuild_is_owed() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<PlainBesideLookup>, _>(|db| filled!(db, index, lookup))?;
    drop(store.open::<Solo<DerivedBesideLookup>>()?);
    assert_eq!(owed(&store)?, ["IndexV1"]);
    let before = store.dump()?;
    for _ in 0..3 {
        drop(store.open::<Solo<DerivedBesideLookup>>()?);
    }
    assert_eq!(store.dump()?, before, "the rebuild stays owed, and nothing is written again for it");
    Ok(())
}

#[test]
fn a_derived_space_dropped_and_declared_again_starts_empty_owing_its_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|db| filled!(db, notes, index))?;
    let old = store.raw()?.meta()?.spaces["test/index"].id;
    store.with::<Solo<Notes>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        Ok(())
    })?;
    store.with::<Solo<Indexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.index.is_empty(&NoTx)?, "nothing of the dropped one comes back");
        Ok(())
    })?;
    assert!(store.raw()?.meta()?.spaces["test/index"].id > old);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_moved_while_its_rebuild_is_owed_still_owes_it() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.index.insert(&mut tx, 1, row("half built"))?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    for _ in 0..2 {
        store.with::<Solo<OwnIndex>, _>(|db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "a move carries the rows and the debt");
            let _: () = assert_eq!(db.test.index.len(&NoTx)?, 1);
            Ok(())
        })?;
        store.with::<Solo<Indexed>, _>(|db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
            Ok(())
        })?;
    }
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_held_blob_space_given_a_variant_owes_its_rebuild_and_one_taken_out_owes_nothing() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Files>, _>(|db| {
        let files = &db.test.files;
        let staged = files.stage(Variant::new("blobs"), b"blob", ChunkSize::MIN)?;
        let mut tx = kerros::BlobWriteTx::new(db.write_tx()?);
        files.commit_held(&mut tx, 1, &[&staged], 2, 3)?;
        tx.commit()??;
        start_rebuilds(db).map(drop)
    })?;
    store.with::<Solo<MoreFiles>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "no blob has a preview yet, so the derivation has to make them");
        let files = &db.test.files;
        let _: () = assert_eq!(files.size_of(&NoTx, 1, Variant::new("blobs"))?, Some(4), "and what's there stays");
        start_rebuilds(db).map(drop)
    })?;
    store.with::<Solo<Files>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "what's left still holds what the derivation built");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}
