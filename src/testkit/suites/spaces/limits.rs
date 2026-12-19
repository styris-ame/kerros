//! Keys a tree can't hold, empty or too long, are refused by every write and read as absent, never a panic
//!
//! lsm-tree holds keys of 1 to 65,535 bytes. A space in `shared` puts two bytes of id before every key, so an empty key
//! fits there and one of 65,534 bytes doesn't, and a composite's part puts its own bytes before the key too. The longest
//! key that fits is stored and read back, and a refused write leaves its transaction usable.

use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::{Result, anyhow};
use kerros::prelude::*;
use kerros::testkit::world::{Solo, chunks, dedicated};
use kerros::testkit::{TempStore, assert_none, run_migration};
use kerros::{
    BlobWriteTx, Change, ChunkSize, Collision, HeldBlobOptions, HeldBlobSpace, KeySource, LargeBlobSpace, Migration, NoTx,
    PersistMode, Placement, ReturnType, SearchSpace, Slice, SpaceGroup, StoreSpace, ToKeySlice, Variant,
};

const MOST: usize = 65_535;

#[derive(SpaceGroup)]
struct Limits {
    shared: StoreSpace<String, Slice>,
    #[space(options = dedicated())]
    dedicated: StoreSpace<String, Slice>,
    #[space(options = dedicated())]
    single: StoreSpace<(), Slice>,
    search: SearchSpace<String>,
    #[space(options = chunks())]
    blobs: LargeBlobSpace<String>,
    #[space(options = HeldBlobOptions { blobs: vec![Variant::new("blobs")], chunks: chunks() })]
    files: HeldBlobSpace<String, String, u8>,
}

fn long(len: usize) -> String {
    "k".repeat(len)
}

/// What came of a call: its error, or the panic it raised
fn outcome<T>(call: impl FnOnce() -> Result<T>) -> std::result::Result<T, String> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(format!("refused: {error:#}")),
        Err(panic) => Err(format!(
            "PANICKED: {}",
            panic
                .downcast_ref::<&str>()
                .map(ToString::to_string)
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default()
        )),
    }
}

fn value() -> Slice {
    Slice::from(&b"v"[..])
}

#[test]
fn the_longest_key_each_tree_holds_is_stored_and_read_back() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Limits>, _>(|db| {
        let spaces = &db.test;
        let (in_shared, in_own) = (long(MOST - 2), long(MOST));
        let mut tx = db.write_tx()?;
        spaces.shared.insert(&mut tx, &in_shared, value())?;
        spaces.dedicated.insert(&mut tx, &in_own, value())?;
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        for (space, key) in [(&spaces.shared, &in_shared), (&spaces.dedicated, &in_own)] {
            assert_eq!(space.get(&NoTx, key)?, Some(value()));
            assert_eq!(space.iter_keys(&NoTx).rev().map(|key| Ok(key?.get().len())).collect::<Result<Vec<_>>>()?, [key.len()]);
            assert_eq!(space.iter_keys_prefixed(&NoTx, key).count(), 1);
            assert_eq!(space.range_keys(&NoTx, (std::ops::Bound::Excluded(key), std::ops::Bound::Unbounded)).count(), 0);
            // A bound of the longest key is that key, neither moved past it nor short of it
            assert_eq!(space.range_keys(&NoTx, key.clone()..).count(), 1, "a range from it takes it in");
            assert_eq!(space.range_keys(&NoTx, ..=key.clone()).count(), 1, "a range through it takes it in");
            assert_eq!(space.range_keys(&NoTx, ..key.clone()).count(), 0, "a range up to it leaves it out");
            assert_eq!(space.range_keys(&NoTx, key.clone()..=key.clone()).rev().count(), 1);
        }
        Ok(())
    })?;
    let raw = store.raw()?;
    assert_eq!(raw.space_rows("test/shared")?[0].0.len(), MOST - 2);
    assert_eq!(raw.rows(&raw.meta()?.spaces["test/dedicated"].tree)?[0].0.len(), MOST);
    Ok(())
}

/// Every write of `key` to `space`, each of which has to be refused, and every read of it, each of which has to read it
/// as absent, with what came of each that didn't
fn check_unstorable<K>(
    name: &str,
    db: &kerros::Database<Solo<Limits>>,
    space: &StoreSpace<K, Slice>,
    key: K,
) -> Result<Vec<String>>
where
    K: KeySource<K> + ToKeySlice<K> + kerros::KeyPrefix<K> + Clone,
{
    let mut problems = Vec::new();
    let mut tx = db.write_tx()?;
    let writes: Vec<(&str, std::result::Result<(), String>)> = vec![
        ("insert", outcome(|| space.insert(&mut tx, key.clone(), value()))),
        (
            "update_or_insert",
            outcome(|| space.update_or_insert(&mut tx, key.clone(), Some, Some(value()), ReturnType::NewValue).map(drop)),
        ),
        (
            "update_or_insert_with",
            outcome(|| space.update_or_insert_with(&mut tx, key.clone(), Some, || Some(value()), ReturnType::OldValue).map(drop)),
        ),
        (
            "try_update_or_insert",
            outcome(|| {
                space
                    .try_update_or_insert(&mut tx, key.clone(), |old| Ok(Some(old)), Some(value()), ReturnType::NewValue)
                    .map(drop)
            }),
        ),
        (
            "try_update_or_insert_with",
            outcome(|| {
                space
                    .try_update_or_insert_with(
                        &mut tx,
                        key.clone(),
                        |old| Ok(Some(old)),
                        || Ok(Some(value())),
                        ReturnType::NewValue,
                    )
                    .map(drop)
            }),
        ),
        ("update_fetch", outcome(|| space.update_fetch(&mut tx, key.clone(), |_| Some(value())).map(drop))),
        ("fetch_update", outcome(|| space.fetch_update(&mut tx, key.clone(), |_| Some(value())).map(drop))),
        ("try_update_fetch", outcome(|| space.try_update_fetch(&mut tx, key.clone(), |_| Ok(Some(value()))).map(drop))),
        ("try_fetch_update", outcome(|| space.try_fetch_update(&mut tx, key.clone(), |_| Ok(Some(value()))).map(drop))),
    ];
    for (method, result) in writes {
        match result {
            Err(refused) if refused.starts_with("refused") => {}
            Err(panicked) => problems.push(format!("`{name}`: `{method}` {panicked}")),
            Ok(()) => problems.push(format!("`{name}`: `{method}` wrote a key the tree can't hold")),
        }
    }

    // What can't be stored reads as absent, and removing it does nothing, all inside the transaction and outside it
    let reads: Vec<(&str, std::result::Result<bool, String>)> = vec![
        ("update", outcome(|| Ok(space.update(&mut tx, key.clone(), Some(value()), ReturnType::NewValue)?.is_none()))),
        ("update_with", outcome(|| Ok(space.update_with(&mut tx, key.clone(), Some, ReturnType::OldValue)?.is_none()))),
        (
            "remove",
            outcome(|| {
                space.remove(&mut tx, key.clone());
                Ok(true)
            }),
        ),
        ("take", outcome(|| Ok(space.take(&mut tx, key.clone())?.is_none()))),
        ("remove_prefixed", outcome(|| Ok(space.remove_prefixed(&mut tx, key.clone())? == 0))),
        ("get", outcome(|| Ok(space.get(&tx, key.clone())?.is_none()))),
        ("contains_key", outcome(|| Ok(!space.contains_key(&tx, key.clone())?))),
        ("size_of", outcome(|| Ok(space.size_of(&tx, key.clone())?.is_none()))),
        ("iter_prefixed", outcome(|| Ok(space.iter_keys_prefixed(&NoTx, key.clone()).count() == 0))),
        ("range from it", outcome(|| Ok(space.range_keys(&NoTx, key.clone()..).count() == 0))),
        ("range to it", outcome(|| Ok(space.range_keys(&NoTx, ..=key.clone()).rev().count() == 0))),
    ];
    for (method, result) in reads {
        match result {
            Ok(true) => {}
            Ok(false) => problems.push(format!("`{name}`: `{method}` found something under a key nothing can be stored under")),
            Err(failed) => problems.push(format!("`{name}`: `{method}` {failed}")),
        }
    }

    // The transaction carries on, and commits nothing
    match outcome(|| {
        space.remove_prefixed(&mut tx, ())?;
        tx.commit()?.map_err(|conflict| anyhow!("{conflict:?}"))
    }) {
        Ok(()) => {}
        Err(failed) => problems.push(format!("`{name}`: the transaction didn't carry on: {failed}")),
    }
    Ok(problems)
}

#[test]
fn regression_a_key_a_tree_cant_hold_is_refused_by_every_write_and_read_as_absent_never_a_panic() -> Result<()> {
    let store = TempStore::new()?;
    let mut problems = Vec::new();
    store.with::<Solo<Limits>, _>(|db| {
        let spaces = &db.test;
        problems.extend(check_unstorable("one byte too long for `shared`", db, &spaces.shared, long(MOST - 1))?);
        problems.extend(check_unstorable("far too long for `shared`", db, &spaces.shared, long(100_000))?);
        problems.extend(check_unstorable("one byte too long for its own tree", db, &spaces.dedicated, long(MOST + 1))?);
        problems.extend(check_unstorable("an empty string in its own tree", db, &spaces.dedicated, String::new())?);
        problems.extend(check_unstorable("`()` in its own tree", db, &spaces.single, ())?);
        Ok(())
    })?;
    assert_none("keys a tree can't hold", &problems);
    let dump = store.dump()?;
    assert!(dump.iter().filter(|(name, _)| *name != "meta").all(|(_, rows)| rows.is_empty()), "nothing was stored");
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn regression_a_word_too_long_to_index_is_left_out_and_the_rest_of_its_document_found() -> Result<()> {
    let store = TempStore::new()?;
    let mut problems = Vec::new();
    store.with::<Solo<Limits>, _>(|db| {
        let search = &db.test.search;
        let huge = long(100_000);
        let indexed = outcome(|| {
            let mut tx = db.write_tx()?;
            search.index_document(&mut tx, "note", &format!("apple {huge} banana"))?;
            tx.commit()?.map_err(|conflict| anyhow!("{conflict:?}"))
        });
        if let Err(failed) = indexed {
            problems.push(format!("indexing a document with a huge word {failed}"));
            return Ok(());
        }
        let found =
            |query: &str| outcome(|| Ok(search.search(&NoTx, query)?.iter().map(|key| key.get().to_owned()).collect::<Vec<_>>()));
        match found("banana") {
            Ok(found) if found == ["note"] => {}
            other => problems.push(format!("a search for another word of it found {other:?}")),
        }
        if let Err(failed) = found(&huge) {
            problems.push(format!("a search for the huge word {failed}"));
        }
        let removed = outcome(|| {
            let mut tx = db.write_tx()?;
            search.remove_document(&mut tx, "note")?;
            tx.commit()?.map_err(|conflict| anyhow!("{conflict:?}"))
        });
        if let Err(failed) = removed {
            problems.push(format!("removing the document {failed}"));
        }
        Ok(())
    })?;
    assert_none("a huge word", &problems);
    let raw = store.raw()?;
    assert!(raw.space_rows("test/search.postings")?.is_empty() && raw.space_rows("test/search.documents")?.is_empty());
    Ok(())
}

#[test]
fn regression_a_document_blob_or_hold_under_a_key_too_long_is_refused_never_a_panic() -> Result<()> {
    let store = TempStore::new()?;
    let mut problems = Vec::new();
    store.with::<Solo<Limits>, _>(|db| {
        let spaces = &db.test;
        let staged = spaces.blobs.stage(b"blob", ChunkSize::MIN)?;
        let variant = Variant::new("blobs");
        let held = spaces.files.stage(variant, b"file", ChunkSize::MIN)?;
        let attempts: Vec<(&str, std::result::Result<(), String>)> = vec![
            (
                "a document id",
                outcome(|| {
                    let mut tx = db.write_tx()?;
                    spaces.search.index_document(&mut tx, long(MOST), "apple")
                }),
            ),
            (
                "a blob key",
                outcome(|| {
                    let mut tx = BlobWriteTx::new(db.write_tx()?);
                    spaces.blobs.commit(&mut tx, long(MOST), &staged).map(drop)
                }),
            ),
            (
                "a held blob's key and holder together",
                outcome(|| {
                    let mut tx = BlobWriteTx::new(db.write_tx()?);
                    spaces.files.commit_held(&mut tx, long(40_000), &[&held], long(40_000), 1).map(drop)
                }),
            ),
        ];
        for (what, result) in attempts {
            match result {
                Err(refused) if refused.starts_with("refused") => {}
                Err(panicked) => problems.push(format!("{what} too long {panicked}")),
                Ok(()) => problems.push(format!("{what} too long was written")),
            }
        }
        Ok(())
    })?;
    assert_none("keys too long", &problems);
    let dump = store.dump()?;
    assert!(
        dump.iter().filter(|(name, _)| *name != "meta").all(|(_, rows)| rows.is_empty()),
        "nothing was left, staged chunks included"
    );
    Ok(())
}

/// Rows keyed by number rekeyed by name, which the row 0 has none of
#[derive(Migration)]
#[migration(group = test)]
struct NameRows {
    rows: Change<StoreSpace<u32, Slice>, StoreSpace<String, Slice>>,
}

impl Migration for NameRows {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            rows: old
                .rows
                .rekey(|number, value| {
                    Ok((
                        if number == 0 {
                            String::new()
                        } else {
                            number.to_string()
                        },
                        value,
                    ))
                })
                .on_collision(Collision::Fail),
        }
    }
}

fn run_names(placement: fn(&str) -> Option<Placement>) -> std::result::Result<Vec<(String, Slice)>, String> {
    outcome(|| {
        let rows = (0..3u32).map(|number| (number, Slice::from(number.to_be_bytes().to_vec())));
        let migrated =
            run_migration::<NameRows>()?.seed::<StoreSpace<u32, Slice>>("test/rows", rows)?.placement(placement).run()?;
        migrated.rows::<StoreSpace<String, Slice>>("test/rows")
    })
}

#[test]
fn regression_a_migration_building_a_key_its_tree_cant_hold_fails_never_a_panic() {
    let built = run_names(|_| Some(Placement::Dedicated(dedicated())));
    assert!(
        matches!(&built, Err(refused) if refused.starts_with("refused") && refused.contains("can't hold a key that encodes to nothing")),
        "{built:?}"
    );

    // In `shared`, the same rows are built, the empty key among them
    let built = run_names(|_| Some(Placement::Shared)).expect("the migration runs");
    assert_eq!(built.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["", "1", "2"]);
}
