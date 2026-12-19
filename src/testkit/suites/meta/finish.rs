//! What every open finishes with: unused trees dropped, `shared` swept when owed, foreign keyspaces left alone

use std::collections::BTreeMap;

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::store::Rows;
use kerros::testkit::world::{Solo, dedicated};
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening};
use kerros::{NoTx, PersistMode, Slice, SpaceGroup, StoreSpace};

type Numbers = StoreSpace<u32, Slice>;

#[derive(SpaceGroup)]
#[allow(dead_code, reason = "it's only opened, to take the id 0")]
struct Filler {
    filler: Numbers,
}

/// Two shared spaces at the ids 0xFE and 0x100, and a dedicated one at 0xFF between them
#[derive(SpaceGroup)]
struct Around {
    filler: Numbers,
    low: Numbers,
    #[space(options = dedicated())]
    middle: Numbers,
    high: Numbers,
}

type Store = Solo<Around>;

const KEYS: [u32; 4] = [0, 1, 0xFF, u32::MAX];

/// A store of `Around` with a row under each of `KEYS` in every space, and its trees as they are then
fn around() -> Result<(TempStore, BTreeMap<String, Rows>)> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Filler>>()?);
    store.raw()?.plant_next_space_id(0xFE)?;
    store.with::<Store, _>(|db| {
        let mut tx = db.write_tx()?;
        for space in [&db.test.filler, &db.test.low, &db.test.middle, &db.test.high] {
            for key in KEYS {
                space.insert(&mut tx, key, Slice::from(&key.to_be_bytes()[..]))?;
            }
        }
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    let placed: BTreeMap<String, (u16, String)> =
        store.raw()?.meta()?.spaces.into_iter().map(|(name, entry)| (name, (entry.id, entry.tree))).collect();
    let expected = [("filler", 0, "shared"), ("high", 0x100, "shared"), ("low", 0xFE, "shared"), ("middle", 0xFF, "space#255")];
    let expected = expected.map(|(name, id, tree)| (format!("test/{name}"), (id, tree.to_owned())));
    assert_eq!(placed, BTreeMap::from(expected));
    let trees = store.dump()?.into_iter().filter(|(name, _)| name != "meta").collect();
    Ok((store, trees))
}

/// Rows in `shared` under every id no space there has, around and between the ones in use, and keys too short to
/// have an id
fn plant_strays(store: &TempStore) -> Result<()> {
    let raw = store.raw()?;
    for id in [1u16, 0xFD, 0xFF, 0x101, 0x1FF, 0xFFFF] {
        for key in [&[][..], &[0], &[0xFF; 4]] {
            raw.insert("shared", &[&id.to_be_bytes()[..], key].concat(), b"stray")?;
        }
    }
    raw.insert("shared", &[0x00], b"short")?;
    raw.insert("shared", &[0x01], b"short")?;
    raw.insert("shared", &[0xFF], b"short")
}

/// Trees named like a space's that no space lives in, with and without recorded settings, and a record with no tree
fn plant_trees(store: &TempStore) -> Result<()> {
    let raw = store.raw()?;
    raw.insert("space#9", b"a", b"orphan")?;
    raw.plant_tree_record("space#9", &dedicated())?;
    raw.insert("space#200", b"b", b"orphan")?;
    raw.plant_tree_record("space#300", &dedicated())?;
    raw.plant_tree_record("space#256", &dedicated())
}

fn without_meta(dump: BTreeMap<String, Rows>) -> BTreeMap<String, Rows> {
    dump.into_iter().filter(|(name, _)| name != "meta").collect()
}

/// Checks the store holds exactly `trees` and records exactly the settings of the trees in use, and audits clean
fn assert_finished(store: &TempStore, trees: &BTreeMap<String, Rows>) -> Result<()> {
    assert_eq!(&without_meta(store.dump()?), trees);
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.trees.keys().collect::<Vec<_>>(), ["shared", "space#255"]);
    assert!(!meta.sweep_owed);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn finish_drops_every_tree_no_space_lives_in_and_its_record() -> Result<()> {
    let (store, trees) = around()?;
    plant_trees(&store)?;
    drop(store.open::<Store>()?);
    assert_finished(&store, &trees)
}

#[test]
fn finish_sweeps_shared_of_every_id_no_space_there_has_when_owed() -> Result<()> {
    let (store, trees) = around()?;
    plant_strays(&store)?;
    store.raw()?.plant_sweep_owed()?;
    store.with::<Store, _>(|db| {
        for space in [&db.test.filler, &db.test.low, &db.test.middle, &db.test.high] {
            assert_eq!(space.iter_keys(&NoTx).map(|key| Ok(key?.get())).collect::<Result<Vec<_>>>()?, KEYS);
        }
        Ok(())
    })?;
    assert_finished(&store, &trees)
}

#[test]
fn an_open_owed_no_sweep_leaves_stray_rows_where_no_space_reads_them() -> Result<()> {
    let (store, trees) = around()?;
    plant_strays(&store)?;
    let planted = store.dump()?;
    store.with::<Store, _>(|db| {
        for space in [&db.test.filler, &db.test.low, &db.test.middle, &db.test.high] {
            assert_eq!(space.len(&NoTx)?, KEYS.len());
            assert_eq!(space.iter(&NoTx).rev().count(), KEYS.len());
        }
        Ok(())
    })?;
    assert_eq!(store.dump()?["shared"], planted["shared"]);
    let problems = store.audit()?;
    assert_eq!(problems.len(), 7, "the audit names each stray id and the short keys: {problems:#?}");

    // Owed a sweep later, the next open sweeps them all
    store.raw()?.plant_sweep_owed()?;
    drop(store.open::<Store>()?);
    assert_finished(&store, &trees)
}

#[test]
fn keyspaces_outside_the_layout_are_left_alone() -> Result<()> {
    let (store, mut trees) = around()?;
    let foreign = [
        "ledger",
        "pages/pages",
        "shared2",
        "Space#9",
        "space#",
        "space#x",
        "space#-1",
        "space#01",
        "space#+9",
        "space#65536",
    ];
    let raw = store.raw()?;
    for name in foreign {
        raw.insert(name, b"kept", name.as_bytes())?;
        trees.insert(name.to_owned(), vec![(b"kept".to_vec(), name.as_bytes().to_vec())]);
    }
    drop(raw);
    drop(store.open::<Store>()?);
    assert_eq!(without_meta(store.dump()?), trees, "every foreign keyspace keeps its rows");
    Ok(())
}

#[test]
fn a_finish_cut_short_at_each_step_finishes_on_the_next_open() -> Result<()> {
    for point in [CrashPoint::Unrecorded, CrashPoint::TreesDropped, CrashPoint::Swept] {
        let (store, trees) = around()?;
        plant_trees(&store)?;
        plant_strays(&store)?;
        store.raw()?.plant_sweep_owed()?;
        store.crash(opening::<Store>, point, 1)?;

        // What each step left done, and what it left for the next open
        let raw = store.raw()?;
        let meta = raw.meta()?;
        assert_eq!(meta.trees.keys().collect::<Vec<_>>(), ["shared", "space#255"], "{point:?}: the records go first");
        assert_eq!(raw.exists("space#9"), point == CrashPoint::Unrecorded, "{point:?}");
        // A sweep isn't synced before it's recorded as done, so a crash can lose any of it, which the next open redoes
        if point != CrashPoint::Swept {
            assert_ne!(raw.rows("shared")?, trees["shared"], "{point:?}: nothing is swept yet");
        }
        assert!(meta.sweep_owed, "{point:?}: the sweep stays owed until it's recorded as done");
        drop(raw);

        drop(store.open::<Store>()?);
        assert_finished(&store, &trees)?;
    }
    Ok(())
}

#[test]
fn regression_a_keyspace_named_like_a_tree_but_not_as_kerros_names_one_is_never_dropped() -> Result<()> {
    let (store, _) = around()?;
    let raw = store.raw()?;
    let lookalikes = ["space#01", "space#+9", "space#007", "space# 3", "space#3 "];
    for name in lookalikes {
        raw.insert(name, b"kept", b"someone else's")?;
    }
    // The one tree kerros does name that way, which no space lives in, goes
    raw.insert("space#3", b"orphan", b"")?;
    drop(raw);
    drop(store.open::<Store>()?);
    let raw = store.raw()?;
    for name in lookalikes {
        assert_eq!(raw.rows(name)?, [(b"kept".to_vec(), b"someone else's".to_vec())], "`{name}` keeps its row");
    }
    assert!(!raw.exists("space#3"), "an orphaned tree kerros named is dropped");
    Ok(())
}

#[test]
fn regression_a_one_byte_key_right_after_an_id_ending_in_0xff_is_swept() -> Result<()> {
    let (store, trees) = around()?;
    let raw = store.raw()?;
    // `low` has 0xFE, so the sweep visits 0xFF's strays and goes on past them, where `[1]` sits before 0x100
    raw.insert("shared", &[0x00, 0xFF, 1], b"stray")?;
    raw.insert("shared", &[0x01], b"short")?;
    raw.insert("shared", &[0x01, 0x00, 0x00], b"stray under high's id, kept")?;
    raw.plant_sweep_owed()?;
    drop(raw);
    drop(store.open::<Store>()?);
    let mut expected = trees["shared"].clone();
    expected.push((vec![0x01, 0x00, 0x00], b"stray under high's id, kept".to_vec()));
    expected.sort();
    assert_eq!(store.raw()?.rows("shared")?, expected, "both strays are gone, and the row under an id in use stays");

    // Swept again with nothing to sweep, nothing changes
    store.raw()?.plant_sweep_owed()?;
    drop(store.open::<Store>()?);
    assert_eq!(store.raw()?.rows("shared")?, expected);
    Ok(())
}
