//! The format guard: what makes a folder a fresh store or one in this format, and what's refused and left as it was

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::world::{NoteKeyV1, NoteV1, Solo, TagKeyV1, dedicated, notes};
use kerros::testkit::{CrashPoint, Raw, Rng, TempStore, assert_none, opening};
use kerros::{NoTx, PersistMode, RkyvSpace, Slice, SpaceGroup, StoreSpace};

#[derive(SpaceGroup)]
struct Notes {
    notes: RkyvSpace<NoteKeyV1, NoteV1>,
    #[space(options = dedicated())]
    tags: StoreSpace<TagKeyV1, Slice>,
}

type Store = Solo<Notes>;

fn not_a_store(store: &TempStore) -> String {
    format!("This folder holds data, but it isn't a kerros store: {}", store.path().display())
}

fn newer(format: u32) -> String {
    format!("This store is in format {format}, which this build doesn't know. It was written by a newer kerros.")
}

const FORMAT: [u8; 4] = 1u32.to_be_bytes();

/// Opens the store, writes a few notes and a tag, and checks they read back and the store audits clean
fn use_store(store: &TempStore) -> Result<()> {
    store.with::<Store, _>(|db| {
        let mut tx = db.write_tx()?;
        for (key, note) in notes(7, 3) {
            db.test.notes.insert(&mut tx, key, note)?;
        }
        db.test.tags.insert(
            &mut tx,
            TagKeyV1 {
                name: "a".into(),
            },
            Slice::from(&b"tag"[..]),
        )?;
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        assert_eq!(db.test.notes.len(&NoTx)?, 3);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

/// Fills a plain fjall store with whatever `fill` writes, and closes it
fn plain(store: &TempStore, fill: impl FnOnce(&Raw) -> Result<()>) -> Result<()> {
    fill(&store.plain()?)
}

#[test]
fn a_fresh_store_writes_meta_format_before_anything_else() -> Result<()> {
    let store = TempStore::new()?;
    store.crash(opening::<Store>, CrashPoint::Created, 1)?;
    let raw = store.raw()?;
    assert_eq!(raw.keyspaces(), ["meta"], "nothing but `meta` exists before the format is written");
    let meta = raw.meta()?;
    assert_eq!(meta.format.as_deref(), Some(&FORMAT[..]));
    assert_eq!(raw.rows("meta")?.len(), 1, "the format is the store's first and only record: {meta:?}");
    drop(raw);

    // Cut short there, it's a store in this format with no spaces yet, which the next open finishes creating
    use_store(&store)?;
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.format.as_deref(), Some(&FORMAT[..]));
    assert!(meta.unknown.is_empty(), "{:?}", meta.unknown);
    assert_eq!(meta.spaces.keys().collect::<Vec<_>>(), ["test/notes", "test/tags"]);
    Ok(())
}

#[test]
fn a_store_created_in_one_go_records_format_one() -> Result<()> {
    let store = TempStore::new()?;
    use_store(&store)?;
    let raw = store.raw()?;
    assert_eq!(
        raw.rows("meta")?.iter().find(|(key, _)| key == b"meta_format").map(|(_, value)| value.clone()),
        Some(FORMAT.to_vec())
    );
    drop(raw);

    assert_eq!(store.dump()?.keys().collect::<Vec<_>>(), ["meta", "shared", "space#1"]);

    // A write shows in the folder's files, so the refusals that compare them would see one
    drop(store.raw()?);
    let before = store.files()?;
    use_store(&store)?;
    assert_ne!(store.files()?, before);
    Ok(())
}

#[test]
fn an_empty_meta_alone_counts_as_fresh() -> Result<()> {
    let store = TempStore::new()?;
    plain(&store, |raw| raw.create_keyspace("meta"))?;
    use_store(&store)?;
    assert_eq!(store.raw()?.meta()?.format.as_deref(), Some(&FORMAT[..]));

    // Its creation cut short again before anything else, it's fresh again
    let store = TempStore::new()?;
    plain(&store, |raw| raw.create_keyspace("meta"))?;
    store.crash(opening::<Store>, CrashPoint::Created, 1)?;
    use_store(&store)
}

#[test]
fn an_empty_meta_beside_another_keyspace_is_refused() -> Result<()> {
    for other in ["shared", "space#0", "ledger"] {
        let store = TempStore::new()?;
        plain(&store, |raw| {
            raw.create_keyspace("meta")?;
            raw.create_keyspace(other)
        })?;
        assert_eq!(store.refusal::<Store>()?, not_a_store(&store), "beside `{other}`");
    }
    Ok(())
}

/// A keyspace name kerros never gives a tree
fn foreign_name(rng: &mut Rng) -> String {
    const WORDS: [&str; 8] = ["ledger", "inbox", "pages", "store_meta", "users", "a.b", "x", "registry"];
    let mut name = rng.pick(&WORDS, "name").to_string();
    if rng.chance(50, "nested") {
        name = format!("{name}/{}", rng.pick(&WORDS, "nested name"));
    }
    if rng.chance(30, "numbered") {
        name.push_str(&rng.below(100, "number").to_string());
    }
    name
}

fn bytes(rng: &mut Rng, most: usize, what: &str) -> Vec<u8> {
    let len = rng.below(most + 1, what);
    (0..len).map(|_| rng.range(0..=255, "byte") as u8).collect()
}

#[test]
fn a_folder_of_keyspaces_without_meta_is_refused_and_left_byte_for_byte() -> Result<()> {
    let mut rng = Rng::new(kerros::testkit::seed());
    for round in 0..12 {
        rng.step(format!("round {round}"));
        let store = TempStore::new()?;
        plain(&store, |raw| {
            for _ in 0..=rng.below(4, "keyspaces") {
                let name = foreign_name(&mut rng);
                if rng.chance(30, "left empty") {
                    raw.create_keyspace(&name)?;
                    continue;
                }
                for _ in 0..=rng.below(50, "rows") {
                    let mut key = bytes(&mut rng, 24, "key length");
                    key.push(0);
                    raw.insert(&name, &key, &bytes(&mut rng, 300, "value length"))?;
                }
            }
            Ok(())
        })?;
        for attempt in ["refused", "refused again"] {
            let refused = store.refusal::<Store>();
            assert!(
                matches!(&refused, Ok(refused) if *refused == not_a_store(&store)),
                "{}",
                rng.report(format!("{attempt}: {refused:?}"))
            );
        }
    }
    Ok(())
}

#[test]
fn a_meta_with_records_but_no_format_is_refused_and_left_byte_for_byte() -> Result<()> {
    type Fill = fn(&Raw) -> Result<()>;
    let layouts: [(&str, Fill); 5] = [
        ("an id counter", |raw| raw.plant_next_space_id(3)),
        ("a record no store has", |raw| raw.insert("meta", b"schema/test/notes", b"1")),
        ("a sweep owed, beside rows in `shared`", |raw| {
            raw.plant_sweep_owed()?;
            raw.insert("shared", &[0, 0, 1], b"row")
        }),
        ("the format under another name", |raw| raw.insert("meta", b"format", &FORMAT)),
        ("a format with a trailing space in its key", |raw| raw.insert("meta", b"meta_format ", &FORMAT)),
    ];
    for (layout, fill) in layouts {
        let store = TempStore::new()?;
        plain(&store, fill)?;
        assert_eq!(store.refusal::<Store>()?, not_a_store(&store), "{layout}");
    }
    Ok(())
}

/// A store this build wrote, with rows in a shared and a dedicated space
fn written() -> Result<TempStore> {
    let store = TempStore::new()?;
    use_store(&store)?;
    Ok(store)
}

#[test]
fn a_newer_format_is_refused_and_left_byte_for_byte() -> Result<()> {
    for format in [2, 3, u32::MAX] {
        let store = written()?;
        store.raw()?.insert("meta", b"meta_format", &format.to_be_bytes())?;
        assert_eq!(store.refusal::<Store>()?, newer(format));
    }

    // On a store with nothing else, the same
    let store = TempStore::new()?;
    plain(&store, |raw| raw.insert("meta", b"meta_format", &2u32.to_be_bytes()))?;
    assert_eq!(store.refusal::<Store>()?, newer(2));
    Ok(())
}

#[test]
fn a_format_that_doesnt_read_is_refused_and_left_byte_for_byte() -> Result<()> {
    for stored in [&b""[..], &[1], &1u64.to_be_bytes(), &1u32.to_le_bytes()] {
        let store = written()?;
        store.raw()?.insert("meta", b"meta_format", stored)?;
        let refused = store.refusal::<Store>()?;
        match stored.len() {
            4 => assert_eq!(refused, newer(u32::from_be_bytes(stored.try_into()?)), "{stored:?}"),
            _ => assert!(refused.starts_with("The store's `meta_format` isn't 4 bytes"), "{stored:?}: {refused}"),
        }
    }
    Ok(())
}

#[test]
fn a_store_without_its_meta_is_refused_and_left_byte_for_byte() -> Result<()> {
    let store = written()?;
    store.raw()?.delete_keyspace("meta")?;
    assert_eq!(store.refusal::<Store>()?, not_a_store(&store));
    Ok(())
}
