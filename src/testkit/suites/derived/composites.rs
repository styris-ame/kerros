//! Derived composite spaces, search, large blobs and held blobs: emptied, dropped or renamed with every part at once
//!
//! A part left behind would hold rows of the old type under a new space, or rows no space owns, so every part's entry,
//! id, tree and rows are checked raw.

#![allow(dead_code, reason = "most groups are only opened, to see what the open does with them")]

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use kerros::testkit::store::Entry;
use kerros::testkit::world::{Solo, chunks};
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening};
use kerros::{BlobWriteTx, ChunkSize, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx, SearchSpace, SpaceGroup, Variant};

use super::{IndexV1, Rows32, owed, parts, rows_at, start_rebuilds};

fn held() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![Variant::new("blobs"), Variant::new("originals")],
        chunks: chunks(),
    }
}

const COMPOSITES: [&str; 3] = ["test/search", "test/blobs", "test/files"];

#[derive(SpaceGroup)]
struct Composites {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    search: SearchSpace<u32>,
    #[space(derived_by = IndexV1, options = chunks())]
    blobs: LargeBlobSpace<u32>,
    #[space(derived_by = IndexV1, options = held())]
    files: HeldBlobSpace<u32, u16, u8>,
}

/// [`Composites`] with each composite's key, or holder, as another type
#[derive(SpaceGroup)]
struct Retyped {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    search: SearchSpace<u64>,
    #[space(derived_by = IndexV1, options = chunks())]
    blobs: LargeBlobSpace<u64>,
    #[space(derived_by = IndexV1, options = held())]
    files: HeldBlobSpace<u32, u32, u8>,
}

/// [`Composites`] with every composite renamed
#[derive(SpaceGroup)]
struct Relabelled {
    notes: Rows32,
    #[space(derived_by = IndexV1)]
    finder: SearchSpace<u32>,
    #[space(derived_by = IndexV1, options = chunks())]
    attachments: LargeBlobSpace<u32>,
    #[space(derived_by = IndexV1, options = held())]
    documents: HeldBlobSpace<u32, u16, u8>,
}

#[derive(SpaceGroup)]
struct NotesOnly {
    notes: Rows32,
}

/// A store whose composites each hold rows in every part, owing no rebuild, with every part's entry
fn filled() -> Result<(TempStore, BTreeMap<String, Entry>)> {
    let store = TempStore::new()?;
    store.with::<Solo<Composites>, _>(|db| {
        let test = &db.test;
        let blob = test.blobs.stage(&[7; 70_000], ChunkSize::MIN)?;
        let (variant, original) = (Variant::new("blobs"), Variant::new("originals"));
        let held = [test.files.stage(variant, &[1; 70_000], ChunkSize::MIN)?, test.files.stage(original, b"o", ChunkSize::MIN)?];
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        for (id, text) in [(1u32, "apple banana"), (2, "banana cherry"), (3, "cherry damson")] {
            test.search.index_document(&mut tx, id, text)?;
        }
        test.blobs.commit(&mut tx, 1, &blob)?;
        test.files.commit_held(&mut tx, 1, &[&held[0], &held[1]], 2, 3)?;
        tx.commit()??;
        start_rebuilds(db).map(drop)
    })?;
    let mut entries = BTreeMap::new();
    for space in COMPOSITES {
        let parts = parts(&store, space)?;
        assert!(parts.len() > 1, "`{space}` is a composite: {:?}", parts.keys());
        entries.extend(parts);
    }
    let empty: Vec<&String> = entries
        .iter()
        .filter(|(name, entry)| !name.ends_with(".staging") && rows_at(&store, entry).is_ok_and(|rows| rows == 0))
        .map(|(name, _)| name)
        .collect();
    assert!(empty.is_empty(), "every part but staging holds something to lose: {empty:?}");
    Ok((store, entries))
}

/// Fails unless none of the parts `before` left a row behind: no row under its id in `shared`, and no tree of its own
fn nothing_left(store: &TempStore, before: &BTreeMap<String, Entry>) -> Result<()> {
    let raw = store.raw()?;
    for (name, entry) in before {
        match entry.tree.as_str() {
            "shared" => assert!(raw.rows_under("shared", &entry.id.to_be_bytes())?.is_empty(), "{name} left rows in `shared`"),
            tree => assert!(!raw.exists(tree), "{name} left its tree `{tree}`"),
        }
    }
    Ok(())
}

#[test]
fn a_derived_composite_stored_as_another_type_is_emptied_with_every_part() -> Result<()> {
    let (store, before) = filled()?;
    store.with::<Solo<Retyped>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let test = &db.test;
        let _: () = assert!(test.search.search(&NoTx, "banana")?.is_empty(), "no document of the old type is found");
        let _: () = assert!(!test.blobs.contains_key(&NoTx, 1u64)?);
        let _: () = assert!(test.files.holds(&NoTx, 1)?.is_empty());
        let _: () = assert_eq!(test.files.size_of(&NoTx, 1, Variant::new("blobs"))?, None);
        Ok(())
    })?;
    let old_ids: BTreeSet<u16> = before.values().map(|entry| entry.id).collect();
    let mut after = BTreeMap::new();
    for space in COMPOSITES {
        after.extend(parts(&store, space)?);
    }
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>(), "the same parts, every one");
    for (name, entry) in &after {
        assert!(!old_ids.contains(&entry.id), "{name} has an id none of the old parts had, not {}", entry.id);
        assert_eq!(rows_at(&store, entry)?, 0, "{name} starts empty");
        assert_eq!(entry.derived_by.as_deref(), Some("IndexV1"), "{name}");
        assert_ne!(entry.hash, before[name].hash, "{name} records the new type");
    }
    nothing_left(&store, &before)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_composite_no_longer_declared_is_dropped_with_every_part() -> Result<()> {
    let (store, before) = filled()?;
    store.with::<Solo<NotesOnly>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    let left: Vec<&String> = meta.spaces.keys().filter(|name| *name != "test/notes").collect();
    assert!(left.is_empty(), "every part goes: {left:?}");
    nothing_left(&store, &before)?;
    assert!(owed(&store)?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_composite_renamed_drops_every_old_part_and_starts_every_new_one_empty() -> Result<()> {
    let (store, before) = filled()?;
    store.with::<Solo<Relabelled>, _>(|db| {
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        let _: () = assert!(db.test.finder.search(&NoTx, "banana")?.is_empty());
        Ok(())
    })?;
    let meta = store.raw()?.meta()?;
    for old in before.keys() {
        assert!(!meta.spaces.contains_key(old), "{old} is dropped");
    }
    for space in ["test/finder", "test/attachments", "test/documents"] {
        let parts = parts(&store, space)?;
        assert!(parts.len() > 1, "{space}: {:?}", parts.keys());
        for (name, entry) in &parts {
            assert_eq!(rows_at(&store, entry)?, 0, "{name}");
        }
    }
    nothing_left(&store, &before)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_derived_composite_declared_as_stored_keeps_every_part() -> Result<()> {
    let (store, before) = filled()?;
    let rows: Vec<usize> = before.values().map(|entry| rows_at(&store, entry)).collect::<Result<_>>()?;
    store.with::<Solo<Composites>, _>(|db| {
        let _: () = assert!(db.pending_rebuilds()?.is_empty());
        let found: Vec<u32> = db.test.search.search(&NoTx, "cherry")?.iter().map(|key| key.get()).collect();
        assert_eq!(found, [2, 3]);
        assert_eq!(db.test.blobs.read_all(&NoTx, 1)?.as_deref(), Some(&[7u8; 70_000][..]));
        Ok(())
    })?;
    let mut after = BTreeMap::new();
    for space in COMPOSITES {
        after.extend(parts(&store, space)?);
    }
    assert_eq!(after, before);
    let after_rows: Vec<usize> = after.values().map(|entry| rows_at(&store, entry)).collect::<Result<_>>()?;
    assert_eq!(after_rows, rows);
    Ok(())
}

#[test]
fn a_derived_composite_is_emptied_with_every_part_in_one_write_whatever_dies_first() -> Result<()> {
    for point in [CrashPoint::Staged, CrashPoint::Unrecorded, CrashPoint::TreesDropped, CrashPoint::Swept] {
        let (store, before) = filled()?;
        store.crash(opening::<Solo<Retyped>>, point, 1)?;
        let meta = store.raw()?.meta()?;
        let emptied: Vec<&String> =
            before.iter().filter(|(name, entry)| meta.spaces[*name].id != entry.id).map(|(name, _)| name).collect();
        assert_eq!(emptied.len(), before.len(), "{point:?}: every part is emptied in the one write, not some: {emptied:?}");
        assert!(meta.rebuilds.contains("IndexV1"), "{point:?}");

        store.with::<Solo<Retyped>, _>(|db| {
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "{point:?}");
            Ok(())
        })?;
        nothing_left(&store, &before)?;
        assert_none("the audit", &store.audit()?);
    }
    Ok(())
}
