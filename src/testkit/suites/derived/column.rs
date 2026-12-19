//! The derived column of 1.4: a derived space never fails an open, it's created, emptied or dropped, owing its rebuild
//!
//! Every change is checked in the raw store: the entry, the id, the `rebuild/` records, and the rows a dropped or
//! emptied space leaves, which have to be gone.

#![allow(dead_code, reason = "most groups are only opened, to see what the open does with them")]

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::store::Rows;
use kerros::testkit::world::{Solo, chunks, dedicated};
use kerros::testkit::{TempStore, assert_none};
use kerros::{ChunkSize, HeldBlobOptions, HeldBlobSpace, NoTx, PersistMode, RkyvSpace, Schema, SpaceGroup, Variant};

use super::{IndexV1, IndexV2, Rows32, owed, row, rows_under, start_rebuilds};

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

/// The index stored as another type
#[derive(SpaceGroup)]
struct Reindexed {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    index: RkyvSpace<u32, u32>,
}

/// The index rebuilt by a derivation renamed
#[derive(SpaceGroup)]
struct Rederived {
    notes: Rows32,
    #[space(derived_by = IndexV2)]
    index: Rows32,
}

/// The index declared plain, as it's stored
#[derive(SpaceGroup)]
struct PlainIndex {
    notes: Rows32,
    index: Rows32,
}

/// The index declared plain, as another type
#[derive(SpaceGroup)]
struct PlainOtherIndex {
    notes: Rows32,
    index: RkyvSpace<u32, u32>,
}

/// The index in a tree of its own
#[derive(SpaceGroup)]
struct OwnIndex {
    notes: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    index: Rows32,
}

/// The index in a tree of its own, as another type
#[derive(SpaceGroup)]
struct OwnReindexed {
    notes: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    index: RkyvSpace<u32, u32>,
}

/// The index declared derived as another type, which was plain
#[derive(SpaceGroup)]
struct PlainTurnedDerived {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    index: RkyvSpace<u32, u32>,
}

/// A second group whose index the same derivation rebuilds
#[derive(SpaceGroup)]
struct Lookups {
    #[space(derived_by = IndexV1)]
    by_name: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    by_date: Rows32,
}

#[derive(Schema)]
struct Twice {
    test: Indexed,
    lookups: Lookups,
}

fn held(blobs: Vec<&'static str>) -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: blobs.into_iter().map(Variant::new).collect(),
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
struct DerivedFiles {
    notes: Rows32,
    #[space(derived_by = IndexV1, options = held(vec!["blobs", "originals"]))]
    files: HeldBlobSpace<u32, u32, u32>,
}

/// [`DerivedFiles`] with its `originals` taken out
#[derive(SpaceGroup)]
struct DerivedFilesFewer {
    notes: Rows32,
    #[space(derived_by = IndexV1, options = held(vec!["blobs"]))]
    files: HeldBlobSpace<u32, u32, u32>,
}

/// Five rows in the notes and the index of a group with `index: Rows32`, and no rebuild owed
macro_rules! fill {
    ($db:expr) => {{
        let db = $db;
        let mut tx = db.write_tx()?;
        for number in 0..5u32 {
            db.test.notes.insert(&mut tx, number, row("note"))?;
            db.test.index.insert(&mut tx, number, row("index"))?;
        }
        db.clear_pending_rebuild(&mut tx, "IndexV1");
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        anyhow::Ok(())
    }};
}

/// A store whose index holds rows and owes no rebuild, with the id of the index and the rows of `shared`
fn indexed() -> Result<(TempStore, u16, Rows)> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|db| fill!(db))?;
    let raw = store.raw()?;
    let meta = raw.meta()?;
    assert!(meta.rebuilds.is_empty(), "the rebuild was started");
    let id = meta.spaces["test/index"].id;
    Ok((store, id, raw.rows("shared")?))
}

/// A store whose index holds rows in a tree of its own and owes no rebuild, with its id
fn own_indexed() -> Result<(TempStore, u16)> {
    let store = TempStore::new()?;
    store.with::<Solo<OwnIndex>, _>(|db| fill!(db))?;
    let meta = store.raw()?.meta()?;
    assert!(meta.rebuilds.is_empty(), "the rebuild was started");
    let index = &meta.spaces["test/index"];
    assert_eq!(index.tree, format!("space#{}", index.id));
    assert_eq!(store.raw()?.rows(&index.tree)?.len(), 5);
    Ok((store, index.id))
}

fn notes_kept(store: &TempStore) -> Result<()> {
    let notes = store.raw()?.space_rows("test/notes")?;
    assert_eq!(notes.len(), 5, "the plain space beside it keeps every row");
    Ok(())
}

#[test]
fn a_new_derived_space_starts_empty_under_a_new_id_owing_its_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Plain>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.notes.insert(&mut tx, 1, row("note"))?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    store.with::<Solo<Indexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert_eq!((index.id, index.derived_by.as_deref()), (1, Some("IndexV1")));
    assert_eq!(meta.rebuilds.iter().collect::<Vec<_>>(), ["IndexV1"]);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_declared_as_stored_opens_with_its_rows_and_writes_nothing() -> Result<()> {
    let (store, id, _) = indexed()?;
    let before = store.dump()?;
    store.with::<Solo<Indexed>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "nothing was emptied, so nothing is owed");
        let _: () = assert_eq!(db.test.index.len(&NoTx)?, 5);
        Ok(())
    })?;
    assert_eq!(store.dump()?, before, "opening it as it's stored changes no row anywhere");
    assert_eq!(store.raw()?.meta()?.spaces["test/index"].id, id);
    Ok(())
}

#[test]
fn a_derived_space_stored_as_another_type_is_emptied_under_a_fresh_id_owing_its_rebuild() -> Result<()> {
    let (store, old, shared) = indexed()?;
    assert_eq!(rows_under(&store, old)?, 5);
    store.with::<Solo<Reindexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert!(index.id > old, "the emptied space has an id no entry has had, {} after {old}", index.id);
    assert_eq!(index.type_name, "RkyvSpace<u32, u32>");
    assert_eq!(rows_under(&store, old)?, 0, "the rows of the old id are swept");
    assert_eq!(store.raw()?.rows("shared")?.len(), shared.len() - 5);
    notes_kept(&store)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn an_emptied_derived_space_keeps_what_its_rebuild_writes_and_is_never_emptied_again() -> Result<()> {
    let (store, ..) = indexed()?;
    store.with::<Solo<Reindexed>, _>(|db| {
        assert_eq!(start_rebuilds(db)?, ["IndexV1"]);
        let mut tx = db.write_tx()?;
        for number in 0..3u32 {
            db.test.index.insert(&mut tx, number, number * 10)?;
        }
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    let id = store.raw()?.meta()?.spaces["test/index"].id;
    store.with::<Solo<Reindexed>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        let rebuilt: Vec<u32> = db.test.index.iter_keys(&NoTx).map(|key| Ok(key?.get())).collect::<Result<_>>()?;
        assert_eq!(rebuilt, [0, 1, 2], "the rebuilt rows stay");
        Ok(())
    })?;
    assert_eq!(rows_under(&store, id)?, 3, "under the id it was emptied to");
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_no_longer_declared_is_dropped_with_the_rebuild_it_was_owed() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.index.insert(&mut tx, 1, row("index"))?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    let id = store.raw()?.meta()?.spaces["test/index"].id;
    assert!(store.raw()?.meta()?.rebuilds.contains("IndexV1"), "the rebuild is still owed");
    store.with::<Solo<Plain>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert!(!meta.spaces.contains_key("test/index"));
    assert!(meta.rebuilds.is_empty(), "no space waits for the rebuild, and its derivation may be gone");
    assert_eq!(rows_under(&store, id)?, 0);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_renamed_derivation_only_updates_the_entry_and_drops_the_old_ones_rebuild() -> Result<()> {
    let (store, id, shared) = indexed()?;
    store.with::<Solo<Rederived>, _>(|db| {
        let _: () = assert_eq!(db.test.index.len(&NoTx)?, 5, "nothing is emptied");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert_eq!((index.id, index.derived_by.as_deref()), (id, Some("IndexV2")));
    assert!(meta.rebuilds.is_empty(), "its own fingerprint change makes the app rebuild it");
    assert_eq!(store.raw()?.rows("shared")?, shared);

    // A rebuild still owed by the old name goes, since no space names it now
    let store = TempStore::new()?;
    drop(store.open::<Solo<Indexed>>()?);
    store.with::<Solo<Rederived>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_space_turned_derived_or_plain_as_the_same_type_keeps_its_rows_and_id() -> Result<()> {
    let (store, id, shared) = indexed()?;
    store.with::<Solo<PlainIndex>, _>(|db| {
        let _: () = assert_eq!(db.test.index.len(&NoTx)?, 5);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert_eq!((meta.spaces["test/index"].id, meta.spaces["test/index"].derived_by.as_deref()), (id, None));
    store.with::<Solo<Indexed>, _>(|db| {
        let _: () = assert_eq!(db.test.index.len(&NoTx)?, 5);
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "a space turned derived keeps its rows, which other code wrote");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert_eq!((meta.spaces["test/index"].id, meta.spaces["test/index"].derived_by.as_deref()), (id, Some("IndexV1")));
    assert_eq!(store.raw()?.rows("shared")?, shared);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_plain_space_declared_derived_as_another_type_is_emptied_owing_its_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<PlainIndex>, _>(|db| fill!(db))?;
    let old = store.raw()?.meta()?.spaces["test/index"].id;
    store.with::<Solo<PlainTurnedDerived>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "declared derived, it's the derivation's to fill");
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert!(index.id > old);
    assert_eq!(index.derived_by.as_deref(), Some("IndexV1"));
    assert_eq!(rows_under(&store, old)?, 0);
    notes_kept(&store)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_declared_plain_as_another_type_is_refused_untouched() -> Result<()> {
    let (store, ..) = indexed()?;
    assert_eq!(
        store.refusal::<Solo<PlainOtherIndex>>()?,
        "`test/index` is stored as `StoreSpace<u32, Slice>`, rebuilt by `IndexV1`, but declared as `RkyvSpace<u32, u32>`, \
         which nothing rebuilds. Declare it with `derived_by` again, or under a name of its own."
    );
    Ok(())
}

#[test]
fn a_new_derived_space_in_a_tree_of_its_own_starts_in_an_empty_tree_owing_its_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Plain>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.notes.insert(&mut tx, 1, row("note"))?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    store.with::<Solo<OwnIndex>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert_eq!(index.tree, format!("space#{}", index.id));
    assert!(store.raw()?.exists(&index.tree), "its tree is created");
    assert!(meta.trees.contains_key(&index.tree), "with its settings recorded");
    assert!(store.raw()?.rows(&index.tree)?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_in_a_tree_of_its_own_stored_as_another_type_gets_a_fresh_tree_and_the_old_one_goes() -> Result<()> {
    let (store, old) = own_indexed()?;
    store.with::<Solo<OwnReindexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert!(index.id > old);
    assert_eq!(index.tree, format!("space#{}", index.id), "a tree named by its new id");
    assert!(store.raw()?.rows(&index.tree)?.is_empty());
    let old_tree = format!("space#{old}");
    assert!(!store.raw()?.exists(&old_tree), "the old tree is dropped");
    assert!(!meta.trees.contains_key(&old_tree), "and its settings forgotten");
    notes_kept(&store)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_in_a_tree_of_its_own_no_longer_declared_takes_its_tree_with_it() -> Result<()> {
    let (store, old) = own_indexed()?;
    store.with::<Solo<Plain>, _>(|_| Ok(()))?;
    let meta = store.raw()?.meta()?;
    assert!(!meta.spaces.contains_key("test/index"));
    let old_tree = format!("space#{old}");
    assert!(!store.raw()?.exists(&old_tree));
    assert!(!meta.trees.contains_key(&old_tree));
    assert!(meta.rebuilds.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_moved_as_the_same_type_keeps_every_row_owing_nothing() -> Result<()> {
    let (store, id, _) = indexed()?;
    let rows = store.raw()?.space_rows("test/index")?;
    store.with::<Solo<OwnIndex>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "a move empties nothing");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.spaces["test/index"].id, id, "a move keeps the id");
    assert_eq!(store.raw()?.space_rows("test/index")?, rows, "every row moved, byte for byte");
    assert_eq!(rows_under(&store, id)?, 0, "and none is left in `shared`");

    store.with::<Solo<Indexed>, _>(|_| Ok(()))?;
    assert_eq!(store.raw()?.space_rows("test/index")?, rows, "and back");
    assert!(owed(&store)?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_space_moved_as_another_type_is_emptied_where_it_moves_and_nothing_is_copied() -> Result<()> {
    let (store, old, _) = indexed()?;
    store.with::<Solo<OwnReindexed>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert!(index.id > old);
    assert_eq!(index.tree, format!("space#{}", index.id));
    assert!(store.raw()?.rows(&index.tree)?.is_empty(), "no row of the old type is carried over");
    assert_eq!(rows_under(&store, old)?, 0);

    // And back into `shared`, where its old rows in the tree go with the tree
    let (store, old) = own_indexed()?;
    store.with::<Solo<Reindexed>, _>(|db| {
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let index = &meta.spaces["test/index"];
    assert_eq!(index.tree, "shared");
    assert_eq!(rows_under(&store, index.id)?, 0);
    assert!(!store.raw()?.exists(&format!("space#{old}")));
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn spaces_new_at_once_in_two_groups_owe_their_shared_derivation_one_rebuild() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Twice, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "listed once, whatever number of spaces wait for it");
        assert_eq!(start_rebuilds(db)?, ["IndexV1"]);
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "and one clear starts it for all of them");
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    for space in ["test/index", "lookups/by_name", "lookups/by_date"] {
        assert_eq!(meta.spaces[space].derived_by.as_deref(), Some("IndexV1"), "{space}");
    }
    assert!(meta.rebuilds.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_variant_taken_out_of_a_derived_held_blob_space_is_dropped_not_refused() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<DerivedFiles>, _>(|db| {
        let files = &db.test.files;
        let (blob, original) = (
            files.stage(Variant::new("blobs"), b"b", ChunkSize::MIN)?,
            files.stage(Variant::new("originals"), b"o", ChunkSize::MIN)?,
        );
        let mut tx = kerros::BlobWriteTx::new(db.write_tx()?);
        files.commit_held(&mut tx, 1, &[&blob, &original], 2, 3)?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    let before = store.raw()?.meta()?;
    let originals = before.spaces["test/files.originals.chunks"].tree.clone();
    store.with::<Solo<DerivedFilesFewer>, _>(|db| {
        let files = &db.test.files;
        let _: () = assert_eq!(files.size_of(&NoTx, 1, Variant::new("blobs"))?, Some(1), "the variant kept keeps its blob");
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    let parts: Vec<&String> = after.spaces.keys().filter(|name| name.contains("originals")).collect();
    assert!(parts.is_empty(), "every part of the variant taken out is dropped: {parts:?}");
    assert!(!store.raw()?.exists(&originals), "and its chunks' tree");
    assert_none("the audit", &store.audit()?);
    Ok(())
}
