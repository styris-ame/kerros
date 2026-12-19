//! A derived space renamed, and its `derived_by` changed: what's dropped, kept and queued, and in which write
//!
//! A renamed field is a space dropped and another created, owing its rebuild. A changed `derived_by` alone only updates
//! the entry, and takes with it, in the same write, a rebuild still owed under the old name that no space needs.

#![allow(dead_code, reason = "most groups are only opened, to see what the open does with them")]

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::world::{AddEmails, ContactKeyV1, ContactV2, Solo, dedicated};
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening};
use kerros::{NoTx, RkyvSpace, Schema, SearchSpace, SpaceGroup};

use super::{CONTACTS, INDEXED, IndexV1, IndexV2, Rows32, owed, parts, released, row, rows_at, rows_under, start_rebuilds};

#[derive(SpaceGroup)]
struct Indexed {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    index: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_index: Rows32,
}

/// [`Indexed`] with both indexes renamed
#[derive(SpaceGroup)]
struct Relabelled {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    lookup: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_lookup: Rows32,
}

/// [`Indexed`] with both fields renamed in the code, and the spaces named as before
#[derive(SpaceGroup)]
struct RenamedInCode {
    notes: Rows32,
    #[space(name = "index", derived_by = IndexV1)]
    lookup: Rows32,
    #[space(name = "own_index", derived_by = IndexV1, options = dedicated())]
    own_lookup: Rows32,
}

/// [`Indexed`] with `index` rebuilt by a derivation renamed, and `own_index` still by the old one
#[derive(SpaceGroup)]
struct HalfRederived {
    notes: Rows32,
    #[space(derived_by = IndexV2)]
    index: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_index: Rows32,
}

/// [`Indexed`] with both rebuilt by a derivation renamed
#[derive(SpaceGroup)]
struct Rederived {
    notes: Rows32,
    #[space(derived_by = IndexV2)]
    index: Rows32,
    #[space(derived_by = IndexV2, options = dedicated())]
    own_index: Rows32,
}

/// [`Indexed`] with `index` rebuilt by a derivation renamed, as another type
#[derive(SpaceGroup)]
struct RederivedRetyped {
    notes: Rows32,
    #[space(derived_by = IndexV2)]
    index: RkyvSpace<u32, u32>,
    #[space(derived_by = IndexV1, options = dedicated())]
    own_index: Rows32,
}

#[derive(SpaceGroup)]
struct Searched {
    #[space(derived_by = IndexV1)]
    search: SearchSpace<u32>,
}

#[derive(SpaceGroup)]
struct Researched {
    #[space(derived_by = IndexV2)]
    search: SearchSpace<u32>,
}

/// A store of [`Indexed`] with five rows in each space, owing no rebuild
fn indexed() -> Result<TempStore> {
    let store = TempStore::new()?;
    store.with::<Solo<Indexed>, _>(|db| {
        let mut tx = db.write_tx()?;
        for number in 0..5u32 {
            for space in [&db.test.notes, &db.test.index, &db.test.own_index] {
                space.insert(&mut tx, number, row("row"))?;
            }
        }
        tx.commit()??;
        start_rebuilds(db).map(drop)
    })?;
    Ok(store)
}

#[test]
fn a_renamed_derived_field_drops_the_old_space_and_starts_the_new_one_empty_owing_its_rebuild() -> Result<()> {
    let store = indexed()?;
    let before = store.raw()?.meta()?;
    let (index, own_index) = (&before.spaces["test/index"], &before.spaces["test/own_index"]);
    store.with::<Solo<Relabelled>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.lookup.is_empty(&NoTx)? && db.test.own_lookup.is_empty(&NoTx)?);
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    for gone in ["test/index", "test/own_index"] {
        assert!(!after.spaces.contains_key(gone), "{gone} is dropped");
    }
    assert_eq!(rows_under(&store, index.id)?, 0, "with its rows");
    assert!(!store.raw()?.exists(&own_index.tree), "and its tree");
    for new in ["test/lookup", "test/own_lookup"] {
        let entry = &after.spaces[new];
        assert!(entry.id > index.id.max(own_index.id), "{new} has an id no entry has had");
        assert_eq!(entry.derived_by.as_deref(), Some("IndexV1"));
        assert_eq!(rows_at(&store, entry)?, 0);
    }
    assert_eq!(store.raw()?.space_rows("test/notes")?.len(), 5);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_field_renamed_in_code_but_named_as_before_keeps_everything() -> Result<()> {
    let store = indexed()?;
    let before = store.dump()?;
    store.with::<Solo<RenamedInCode>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        let _: () = assert_eq!((db.test.lookup.len(&NoTx)?, db.test.own_lookup.len(&NoTx)?), (5, 5));
        Ok(())
    })?;
    assert_eq!(store.dump()?, before, "the store's names are the spaces', not the fields'");
    Ok(())
}

#[test]
fn a_changed_derived_by_alone_updates_the_entry_keeps_the_rows_and_queues_nothing() -> Result<()> {
    let store = indexed()?;
    let mut before = store.dump()?;
    let entries = store.raw()?.meta()?.spaces;
    store.with::<Solo<Rederived>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty(), "the new derivation's fingerprint is what rebuilds it");
        let _: () = assert_eq!((db.test.index.len(&NoTx)?, db.test.own_index.len(&NoTx)?), (5, 5));
        Ok(())
    })?;
    let after_entries = store.raw()?.meta()?.spaces;
    for space in ["test/index", "test/own_index"] {
        let (old, new) = (&entries[space], &after_entries[space]);
        assert_eq!(new.derived_by.as_deref(), Some("IndexV2"), "{space}");
        assert_eq!((new.id, &new.tree, new.hash, &new.type_name), (old.id, &old.tree, old.hash, &old.type_name), "{space}");
    }
    let mut after = store.dump()?;
    for dump in [&mut before, &mut after] {
        dump.get_mut("meta").expect("a store has meta").retain(|(key, _)| !key.starts_with(b"space/test/"));
    }
    assert_eq!(after, before, "nothing but the two entries changed");
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_changed_derived_by_keeps_the_old_rebuild_while_another_space_still_names_it() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Indexed>>()?);
    assert_eq!(owed(&store)?, ["IndexV1"]);
    store.with::<Solo<HalfRederived>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "`own_index` still waits for it");
        Ok(())
    })?;
    store.with::<Solo<Rederived>, _>(|db| {
        // `own_index` joins IndexV2, which already rebuilt `index`, so no fingerprint change will rebuild it
        assert_eq!(db.pending_rebuilds()?, ["IndexV2"], "with no space naming IndexV1, its rebuild goes");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_changed_derived_by_and_type_together_empty_the_space_owing_the_new_derivation_alone() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Indexed>>()?);
    store.with::<Solo<RederivedRetyped>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1", "IndexV2"], "`own_index` still waits for the old one");
        Ok(())
    })?;
    let store = indexed()?;
    let old = store.raw()?.meta()?.spaces["test/index"].id;
    store.with::<Solo<RederivedRetyped>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV2"], "the emptied space waits for its new derivation, and only that");
        let _: () = assert!(db.test.index.is_empty(&NoTx)?);
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    assert!(meta.spaces["test/index"].id > old);
    assert_eq!(meta.spaces["test/index"].derived_by.as_deref(), Some("IndexV2"));
    assert_eq!(rows_under(&store, old)?, 0);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_changed_derived_by_reaches_every_part_of_a_composite_space() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Searched>, _>(|db| {
        let mut tx = db.write_tx()?;
        for (id, text) in [(1u32, "apple banana"), (2, "banana cherry")] {
            db.test.search.index_document(&mut tx, id, text)?;
        }
        tx.commit()??;
        start_rebuilds(db).map(drop)
    })?;
    let before = parts(&store, "test/search")?;
    assert!(before.len() > 1, "a search space has parts: {:?}", before.keys());
    let counts: Vec<usize> = before.values().map(|entry| rows_at(&store, entry)).collect::<Result<_>>()?;
    store.with::<Solo<Researched>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        let found: Vec<u32> = db.test.search.search(&NoTx, "banana")?.iter().map(|key| key.get()).collect();
        assert_eq!(found, [1, 2], "every part kept its rows, so a search still finds both");
        Ok(())
    })?;
    let after = parts(&store, "test/search")?;
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>());
    for ((name, old), new) in before.iter().zip(after.values()) {
        assert_eq!(new.derived_by.as_deref(), Some("IndexV2"), "{name}");
        assert_eq!((new.id, &new.tree), (old.id, &old.tree), "{name}");
    }
    let after_counts: Vec<usize> = after.values().map(|entry| rows_at(&store, entry)).collect::<Result<_>>()?;
    assert_eq!(after_counts, counts);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

/// [`super::Contacts`] after `AddEmails`, with `index` and `own_index` rebuilt by a derivation renamed
#[derive(SpaceGroup)]
struct ContactsRederived {
    contacts: RkyvSpace<ContactKeyV1, ContactV2>,
    #[space(derived_by = IndexV2)]
    index: Rows32,
    #[space(derived_by = IndexV2, options = dedicated())]
    own_index: Rows32,
    #[space(derived_by = super::CacheV1)]
    cache: Rows32,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct ReleasedRederived {
    contacts: ContactsRederived,
}

#[test]
fn a_rebuild_owed_under_a_derivation_renamed_goes_in_the_write_that_renames_it_whatever_dies_first() -> Result<()> {
    for point in [CrashPoint::MigrationFreed, CrashPoint::Staged, CrashPoint::Unrecorded, CrashPoint::TreesDropped] {
        let store = released(false)?;
        assert_eq!(owed(&store)?, ["CacheV1", "IndexV1"]);
        store.crash(opening::<ReleasedRederived>, point, 1)?;
        let meta = store.raw()?.meta()?;
        let renamed = meta.spaces["contacts/index"].derived_by.as_deref() == Some("IndexV2");
        let own_renamed = meta.spaces["contacts/own_index"].derived_by.as_deref() == Some("IndexV2");
        let still_owed = meta.rebuilds.contains("IndexV1");
        assert_eq!(renamed, own_renamed, "{point:?}: both entries change in one write");
        assert_eq!(renamed, !still_owed, "{point:?}: the old name's rebuild goes in the write that renames it, and only then");
        assert_eq!(renamed, point != CrashPoint::MigrationFreed, "{point:?}");
        assert!(meta.rebuilds.contains("CacheV1"), "{point:?}: a rebuild some space still waits for stays");
        assert!(!meta.rebuilds.contains("IndexV2"), "{point:?}: the new name owes nothing");

        store.with::<ReleasedRederived, _>(|db| {
            assert_eq!(db.pending_rebuilds()?, ["CacheV1"], "{point:?}");
            let _: () = assert_eq!(db.contacts.contacts.len(&NoTx)?, CONTACTS as usize);
            let kept = (db.contacts.index.len(&NoTx)?, db.contacts.own_index.len(&NoTx)?);
            assert_eq!(kept, (INDEXED as usize, INDEXED as usize), "{point:?}: a renamed derivation empties nothing");
            Ok(())
        })?;
        assert_none("the audit", &store.audit()?);
    }
    Ok(())
}
