//! No space reads or removes another's rows, across neighbouring ids, the carry to 0x0100, the last id and edge keys
//!
//! An empty key is stored and read back, or refused, never a panic.

use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::store::Rows;
use kerros::testkit::world::{Solo, dedicated};
use kerros::testkit::{TempStore, assert_none};
use kerros::{KeySource, NoTx, PersistMode, Slice, SpaceGroup, SpaceKey, StoreSpace};

type Numbers = StoreSpace<u32, Slice>;
type Strings = StoreSpace<String, Slice>;
type Words = StoreSpace<[u8; 4], Slice>;
type Single = StoreSpace<(), Slice>;

#[derive(SpaceGroup)]
#[allow(dead_code, reason = "it's only opened, to take the id 0")]
struct Filler {
    filler: Numbers,
}

/// Shared spaces at 0xFE to 0x102, after the filler at 0, and a dedicated one with keys of all 0xFF
#[derive(SpaceGroup)]
struct Neighbours {
    filler: Numbers,
    below: Strings,
    low: Words,
    high: Strings,
    above: Words,
    single: Single,
    #[space(options = dedicated())]
    own: Words,
}

const STRINGS: [&str; 3] = ["", "a", "\u{10FFFF}"];
const WORDS: [[u8; 4]; 3] = [[0; 4], [0, 0xFF, 0, 0xFF], [0xFF; 4]];

/// The value a row holds: its key's body, marked, so a row read as another space's shows
fn value(body: &[u8]) -> Slice {
    Slice::from([body, b"!"].concat())
}

fn bodies<K: KeySource<K>>(keys: impl Iterator<Item = Result<SpaceKey<K>>>) -> Result<Vec<Vec<u8>>> {
    keys.map(|key| Ok(key?.get_slice().to_vec())).collect()
}

/// Every read of `space` against `own`, the bodies of the keys it holds in order: every scan whole and reversed, every
/// bound and prefix at each of its keys, and every point read
fn check_reads<K: KeySource<K>>(name: &str, space: &StoreSpace<K, Slice>, own: &[Vec<u8>]) -> Result<Vec<String>>
where
    StoreSpace<K, Slice>: WriteSpace<Key = K, Value = Slice>,
{
    let mut problems = Vec::new();
    macro_rules! expect {
        ($what:expr, $read:expr, $expected:expr) => {
            let (read, expected) = ($read, $expected);
            if read != expected {
                problems.push(format!("`{name}`: {} read {read:x?}, not {expected:x?}", $what));
            }
        };
    }
    let reversed: Vec<Vec<u8>> = own.iter().rev().cloned().collect();
    expect!("`iter_keys`", bodies(space.iter_keys(&NoTx))?, own.to_vec());
    expect!("`iter_keys`, reversed", bodies(space.iter_keys(&NoTx).rev())?, reversed.clone());
    expect!("`range_keys(..)`", bodies(space.range_keys(&NoTx, ..))?, own.to_vec());
    expect!("`range_keys(..)`, reversed", bodies(space.range_keys(&NoTx, ..).rev())?, reversed);
    expect!("the scan under `()`", bodies(space.iter_keys_prefixed(&NoTx, ()))?, own.to_vec());
    let values: Vec<Vec<u8>> = space.iter_values(&NoTx).map(|value| Ok(value?.to_vec())).collect::<Result<_>>()?;
    expect!("`iter_values`", values, own.iter().map(|body| value(body).to_vec()).collect::<Vec<_>>());
    expect!("`len`", space.len(&NoTx)?, own.len());
    expect!("`is_empty`", space.is_empty(&NoTx)?, own.is_empty());
    let first = space.first_key_value(&NoTx).map(|guard| guard.key()).transpose()?.map(|key| key.get_slice().to_vec());
    expect!("`first_key_value`", first, own.first().cloned());
    let last = space.last_key_value(&NoTx).map(|guard| guard.key()).transpose()?.map(|key| key.get_slice().to_vec());
    expect!("`last_key_value`", last, own.last().cloned());

    let keys: Vec<SpaceKey<K>> = space.iter_keys(&NoTx).collect::<Result<_>>()?;
    for key in &keys {
        let body = key.get_slice().to_vec();
        let after: Vec<Vec<u8>> = own.iter().filter(|other| **other > body).cloned().collect();
        let before: Vec<Vec<u8>> = own.iter().filter(|other| **other < body).cloned().collect();
        let through: Vec<Vec<u8>> = own.iter().filter(|other| **other <= body).cloned().collect();
        let under: Vec<Vec<u8>> = own.iter().filter(|other| other.starts_with(&body)).cloned().collect();
        expect!(format!("past {body:x?}"), bodies(space.range_keys(&NoTx, (Excluded(key), Unbounded)))?, after.clone());
        let mut back = bodies(space.range_keys(&NoTx, (Excluded(key), Unbounded)).rev())?;
        back.reverse();
        expect!(format!("past {body:x?}, reversed"), back, after);
        expect!(format!("before {body:x?}"), bodies(space.range_keys(&NoTx, (Unbounded, Excluded(key))))?, before);
        expect!(format!("through {body:x?}"), bodies(space.range_keys(&NoTx, (Unbounded, Included(key))))?, through);
        expect!(format!("under {body:x?}"), bodies(space.iter_keys_prefixed(&NoTx, key))?, under.clone());
        let mut back = bodies(space.iter_keys_prefixed(&NoTx, key).rev())?;
        back.reverse();
        expect!(format!("under {body:x?}, reversed"), back, under);
        let read = space.get(&NoTx, key)?.map(|read| read.to_vec());
        expect!(format!("`get` of {body:x?}"), read, Some(value(&body).to_vec()));
    }
    Ok(problems)
}

/// The store `Neighbours` makes with its spaces placed after the id `start`, and the rows it holds
fn neighbours(start: u32) -> Result<TempStore> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Filler>>()?);
    store.raw()?.plant_next_space_id(start)?;
    store.with::<Solo<Neighbours>, _>(|db| {
        let spaces = &db.test;
        let mut tx = db.write_tx()?;
        for number in [0, 1, u32::MAX] {
            spaces.filler.insert(&mut tx, number, value(&number.to_be_bytes()))?;
        }
        for key in STRINGS {
            spaces.below.insert(&mut tx, key, value(key.as_bytes()))?;
            spaces.high.insert(&mut tx, key, value(key.as_bytes()))?;
        }
        for key in WORDS {
            spaces.low.insert(&mut tx, key, value(&key))?;
            spaces.above.insert(&mut tx, key, value(&key))?;
            spaces.own.insert(&mut tx, key, value(&key))?;
        }
        spaces.single.insert(&mut tx, (), value(&[]))?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    Ok(store)
}

fn strings() -> Vec<Vec<u8>> {
    STRINGS.iter().map(|key| key.as_bytes().to_vec()).collect()
}

fn words() -> Vec<Vec<u8>> {
    WORDS.iter().map(|key| key.to_vec()).collect()
}

/// Every read of every space of `Neighbours`, each holding `own` but those `removed` has emptied
fn check_neighbours(db: &kerros::Database<Solo<Neighbours>>, removed: &[&str]) -> Result<Vec<String>> {
    let held = |name: &str, own: Vec<Vec<u8>>| {
        if removed.contains(&name) {
            Vec::new()
        } else {
            own
        }
    };
    let spaces = &db.test;
    let numbers: Vec<Vec<u8>> = [0u32, 1, u32::MAX].iter().map(|number| number.to_be_bytes().to_vec()).collect();
    let mut problems = check_reads("filler", &spaces.filler, &numbers)?;
    problems.extend(check_reads("below", &spaces.below, &held("below", strings()))?);
    problems.extend(check_reads("low", &spaces.low, &held("low", words()))?);
    problems.extend(check_reads("high", &spaces.high, &held("high", strings()))?);
    problems.extend(check_reads("above", &spaces.above, &held("above", words()))?);
    problems.extend(check_reads("single", &spaces.single, &held("single", vec![Vec::new()]))?);
    problems.extend(check_reads("own", &spaces.own, &held("own", words()))?);
    Ok(problems)
}

/// What `shared` should hold: each space's rows behind its id, as the store's entries number them
fn shared_rows(store: &TempStore, removed: &[&str]) -> Result<Rows> {
    let meta = store.raw()?.meta()?;
    let mut expected = BTreeMap::new();
    let mut add = |name: &str, own: Vec<Vec<u8>>| {
        if removed.contains(&name) {
            return;
        }
        let id = meta.spaces[&format!("test/{name}")].id.to_be_bytes();
        for body in own {
            expected.insert([&id[..], &body].concat(), value(&body).to_vec());
        }
    };
    add("filler", [0u32, 1, u32::MAX].iter().map(|number| number.to_be_bytes().to_vec()).collect());
    add("below", strings());
    add("low", words());
    add("high", strings());
    add("above", words());
    add("single", vec![Vec::new()]);
    Ok(expected.into_iter().collect())
}

#[test]
fn no_space_reads_or_removes_a_neighbours_rows_across_the_carry_from_0x00ff_to_0x0100() -> Result<()> {
    let store = neighbours(0xFE)?;
    let meta = store.raw()?.meta()?;
    let ids: Vec<(&str, u16)> = ["below", "low", "high", "above", "single"]
        .map(|name| (name, meta.spaces[&format!("test/{name}")].id))
        .to_vec();
    assert_eq!(ids, [("below", 0xFE), ("low", 0xFF), ("high", 0x100), ("above", 0x101), ("single", 0x102)]);
    let expected = shared_rows(&store, &[])?;
    assert_eq!(store.raw()?.rows("shared")?, expected, "every key is its id, then its body as written");

    store.with::<Solo<Neighbours>, _>(|db| {
        assert_none("reads before any removal", &check_neighbours(db, &[])?);
        assert_eq!(db.test.below.get(&NoTx, "")?, Some(value(b"")), "`below`'s empty key is its own");
        assert_eq!(db.test.high.get(&NoTx, "")?, Some(value(b"")), "and `high`'s its own");

        // Removing everything under each space's every prefix touches only its own rows
        let mut tx = db.write_tx()?;
        assert_eq!(db.test.low.remove_prefixed(&mut tx, [0xFF; 4])?, 1);
        assert_eq!(db.test.low.remove_prefixed(&mut tx, ())?, 2);
        assert_eq!(db.test.below.remove_prefixed(&mut tx, "")?, 3, "an empty string is a prefix of every string");
        assert_eq!(db.test.single.remove_prefixed(&mut tx, ())?, 1);
        tx.commit()??;
        assert_none("reads after the removals", &check_neighbours(db, &["low", "below", "single"])?);
        Ok(())
    })?;
    let expected = shared_rows(&store, &["low", "below", "single"])?;
    assert_eq!(store.raw()?.rows("shared")?, expected);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[derive(SpaceGroup)]
struct Last {
    filler: Numbers,
    last: Words,
}

#[derive(SpaceGroup)]
#[allow(dead_code, reason = "it's only opened, to be refused")]
struct PastLast {
    filler: Numbers,
    last: Words,
    beyond: Words,
}

#[test]
fn the_last_id_reads_to_the_end_of_shared_and_no_space_can_take_an_id_past_it() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Filler>>()?);
    store.raw()?.plant_next_space_id(0xFFFF)?;
    store.with::<Solo<Last>, _>(|db| {
        let mut tx = db.write_tx()?;
        for key in WORDS {
            db.test.last.insert(&mut tx, key, value(&key))?;
        }
        db.test.filler.insert(&mut tx, u32::MAX, value(&u32::MAX.to_be_bytes()))?;
        tx.commit()??;
        assert_none("reads of the last id", &check_reads("last", &db.test.last, &words())?);
        assert_none("reads of the first", &check_reads("filler", &db.test.filler, &[u32::MAX.to_be_bytes().to_vec()])?);
        Ok(())
    })?;
    assert_eq!(store.raw()?.meta()?.spaces["test/last"].id, 0xFFFF);
    assert_eq!(store.raw()?.rows("shared")?.last().map(|(key, _)| key.clone()), Some(vec![0xFF; 6]));

    let refused = store.refusal::<Solo<PastLast>>()?;
    assert_eq!(refused, "Every one of the 65,536 space ids has been used, so no new space can be added");
    store.with::<Solo<Last>, _>(|db| {
        assert_none("reads after the refusal", &check_reads("last", &db.test.last, &words())?);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[derive(SpaceGroup)]
struct Empties {
    strings: Strings,
    single: Single,
    #[space(options = dedicated())]
    dedicated_strings: Strings,
    #[space(options = dedicated())]
    dedicated_single: Single,
}

/// Writes an empty key and reads it back, as the error when the write is refused, and fails if it panics
fn empty_key<K>(db: &kerros::Database<Solo<Empties>>, space: &StoreSpace<K, Slice>, key: K) -> Result<Option<Slice>, String>
where
    K: KeySource<K> + kerros::ToKeySlice<K> + Clone,
{
    let written = catch_unwind(AssertUnwindSafe(|| -> Result<Option<Slice>> {
        let mut tx = db.write_tx()?;
        space.insert(&mut tx, key.clone(), value(&[]))?;
        tx.commit()??;
        space.get(&NoTx, key)
    }));
    match written {
        Ok(read) => read.map_err(|error| format!("{error:#}")),
        Err(panic) => panic!("writing an empty key panicked: {}", panic_message(&panic)),
    }
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".into())
}

#[test]
fn regression_an_empty_key_is_stored_in_shared_and_refused_by_a_tree_of_its_own_never_a_panic() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Empties>, _>(|db| {
        let spaces = &db.test;
        assert_eq!(empty_key(db, &spaces.strings, String::new()), Ok(Some(value(&[]))));
        assert_eq!(empty_key(db, &spaces.single, ()), Ok(Some(value(&[]))));
        let trees = |name: &str| store_tree(db, name);
        for (refused, name) in [
            (empty_key(db, &spaces.dedicated_strings, String::new()), "dedicated_strings"),
            (empty_key(db, &spaces.dedicated_single, ()), "dedicated_single"),
        ] {
            let expected = format!(
                "`{}` can't hold a key that encodes to nothing, like an empty string or `()`. Only a space in `shared` can, since its id comes before every key there.",
                trees(name)
            );
            assert_eq!(refused, Err(expected), "`{name}`");
        }

        // A refused write leaves the database writing
        let mut tx = db.write_tx()?;
        spaces.dedicated_strings.insert(&mut tx, "a", value(b"a"))?;
        tx.commit()??;
        let _: () = assert_eq!(spaces.dedicated_strings.len(&NoTx)?, 1);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

/// The tree the space `test/{name}` of the open store lives in
fn store_tree(db: &kerros::Database<Solo<Empties>>, name: &str) -> String {
    let raw = kerros::testkit::Raw::of(db);
    raw.meta().expect("the meta reads").spaces[&format!("test/{name}")].tree.clone()
}

#[derive(SpaceGroup)]
struct SharedStrings {
    strings: Strings,
}

#[derive(SpaceGroup)]
struct DedicatedStrings {
    #[space(options = dedicated())]
    strings: Strings,
}

#[test]
fn regression_a_space_holding_a_key_too_long_for_shared_is_refused_the_move_into_it_untouched() -> Result<()> {
    let store = TempStore::new()?;
    let longest = "k".repeat(65_535);
    store.with::<Solo<DedicatedStrings>, _>(|db| {
        let mut tx = db.write_tx()?;
        for key in ["a", longest.as_str()] {
            db.test.strings.insert(&mut tx, key, value(b"v"))?;
        }
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    assert_eq!(
        store.refusal::<Solo<SharedStrings>>()?,
        "`test/strings` holds a key of 65535 bytes, too long to move into `shared`, where its id comes before it. Keep it in a tree of its own, or remove that row first."
    );
    store.with::<Solo<DedicatedStrings>, _>(|db| {
        let _: () = assert_eq!(db.test.strings.len(&NoTx)?, 2);
        Ok(())
    })?;

    // Without that row, it moves
    store.with::<Solo<DedicatedStrings>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.strings.remove(&mut tx, longest.as_str());
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    store.with::<Solo<SharedStrings>, _>(|db| {
        let _: () = assert_eq!(db.test.strings.len(&NoTx)?, 1);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}
