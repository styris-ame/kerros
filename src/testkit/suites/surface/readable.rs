//! `AsReadable`: a wrapper reads every space exactly as the transaction, snapshot or `NoTx` it wraps
//!
//! Every read of every kind of space, shared and dedicated, is written down through the wrapper and through what it
//! wraps, with uncommitted writes in the transaction and commits after the snapshot, so a wrapper reading anything else,
//! like the latest data, shows.

use std::ops::Bound::{Excluded, Included, Unbounded};

use anyhow::Result;
use easy_rkyv::{TrustedRkyv, TrustedRkyvImpl};
use kerros::prelude::*;
use kerros::testkit::TempStore;
use kerros::testkit::world::{ContactKeyV1, NoteKeyV1, NoteV1, Solo, chunks, dedicated};
use kerros::{
    AliasSpace, AsReadable, BlobWriteTx, ChunkSize, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx, Prefix, Readable,
    RkyvSpace, SearchSpace, Slice, SpaceGroup, SpaceKey, StoreSpace, Variant,
};

type Key = NoteKeyV1;
type Notes = RkyvSpace<Key, NoteV1>;
type Bytes = StoreSpace<Key, Slice>;
type Aliases = AliasSpace<Key, ContactKeyV1>;

fn held() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![Variant::new("blobs"), Variant::new("originals")],
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
struct Every {
    notes: Notes,
    bytes: Bytes,
    aliases: Aliases,
    #[space(options = dedicated())]
    own_notes: Notes,
    #[space(options = dedicated())]
    own_bytes: Bytes,
    #[space(options = dedicated())]
    own_aliases: Aliases,
    search: SearchSpace<u32>,
    #[space(options = chunks())]
    blobs: LargeBlobSpace<u32>,
    #[space(options = held())]
    files: HeldBlobSpace<u32, u16, u8>,
}

type Store = Solo<Every>;

/// Reads through whatever it wraps, as an app's own transaction type does
struct Wrapped<T>(T);

impl<T: Readable> AsReadable for Wrapped<T> {
    type Inner = T;

    fn readable(&self) -> &T {
        &self.0
    }
}

fn key(contact: u32, at: u64) -> Key {
    Key {
        contact,
        at,
    }
}

/// How a value of each kind is written down
trait Shown {
    fn shown(self) -> Result<String>;
}

impl Shown for TrustedRkyv<NoteV1> {
    fn shown(self) -> Result<String> {
        Ok(self.deserialize_untrusted()?.text)
    }
}

impl Shown for Slice {
    fn shown(self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self).into_owned())
    }
}

impl Shown for SpaceKey<ContactKeyV1> {
    fn shown(self) -> Result<String> {
        Ok(self.get().id.to_string())
    }
}

/// Every read of a space of rows through `tx`, written down in order
fn rows<S>(name: &str, space: &S, tx: &impl Readable) -> Result<Vec<String>>
where
    S: ReadSpace<Key = Key>,
    S::Value: Shown,
{
    let row = |row: Result<(SpaceKey<Key>, S::Value)>| -> Result<String> {
        let (key, value) = row?;
        let key = key.get();
        Ok(format!("{}/{}={}", key.contact, key.at, value.shown()?))
    };
    let all = |rows: &mut dyn Iterator<Item = Result<(SpaceKey<Key>, S::Value)>>| -> Result<String> {
        Ok(rows.map(row).collect::<Result<Vec<_>>>()?.join(" "))
    };
    let keys = |keys: &mut dyn Iterator<Item = Result<SpaceKey<Key>>>| -> Result<String> {
        Ok(keys.map(|key| Ok(format!("{:?}", key?.get()))).collect::<Result<Vec<_>>>()?.join(" "))
    };
    let values = |values: &mut dyn Iterator<Item = Result<S::Value>>| -> Result<String> {
        Ok(values.map(|value| value?.shown()).collect::<Result<Vec<_>>>()?.join(" "))
    };
    let mut read = vec![format!("{name} len {} empty {}", space.len(tx)?, space.is_empty(tx)?)];
    for probe in [key(1, 0), key(1, 1), key(2, 5), key(3, 0), key(9, 9)] {
        let got = space.get(tx, probe.clone())?.map(Shown::shown).transpose()?;
        let (contains, size) = (space.contains_key(tx, probe.clone())?, space.size_of(tx, probe.clone())?);
        read.push(format!("{name} get {probe:?} {got:?} {contains} {size:?}"));
    }
    let edge = |guard: Option<kerros::DataGuard<S>>| guard.map(|guard| row(guard.into_inner())).transpose();
    read.push(format!("{name} first {:?} last {:?}", edge(space.first_key_value(tx))?, edge(space.last_key_value(tx))?));
    read.push(format!("{name} iter {}", all(&mut space.iter(tx))?));
    read.push(format!("{name} rev {}", all(&mut space.iter(tx).rev())?));
    read.push(format!("{name} keys {}", keys(&mut space.iter_keys(tx))?));
    read.push(format!("{name} values {}", values(&mut space.iter_values(tx).rev())?));
    read.push(format!("{name} guarded {}", keys(&mut space.iter_guarded(tx).map(|guard| Ok(guard.key()?)))?));
    read.push(format!("{name} page {}", all(&mut space.iter(tx).skip(1).take(2))?));
    for contact in [1u32, 2, 3, 9] {
        let prefix = Prefix::new(contact);
        read.push(format!("{name} prefixed {contact} {}", all(&mut space.iter_prefixed(tx, prefix.clone()))?));
        read.push(format!("{name} prefixed rev {contact} {}", all(&mut space.iter_prefixed(tx, prefix.clone()).rev())?));
        read.push(format!("{name} prefixed keys {contact} {}", keys(&mut space.iter_keys_prefixed(tx, prefix.clone()))?));
        read.push(format!("{name} prefixed values {contact} {}", values(&mut space.iter_values_prefixed(tx, prefix.clone()))?));
        let guarded = keys(&mut space.iter_guarded_prefixed(tx, prefix.clone()).map(|guard| Ok(guard.key()?)))?;
        read.push(format!("{name} prefixed guarded {contact} {guarded}"));
        let first = space.first_prefixed(tx, prefix.clone())?.map(|first| row(Ok(first))).transpose()?;
        read.push(format!("{name} first prefixed {contact} {first:?} {}", space.contains_prefixed(tx, prefix)?));
    }
    let (low, high) = (Prefix::new(key(1, 1)), Prefix::new(key(3, 0)));
    read.push(format!("{name} range {}", all(&mut space.range(tx, low.clone()..high.clone()))?));
    read.push(format!("{name} range rev {}", all(&mut space.range(tx, low.clone()..=high.clone()).rev())?));
    read.push(format!("{name} range keys {}", keys(&mut space.range_keys(tx, low.clone()..))?));
    read.push(format!("{name} range values {}", values(&mut space.range_values(tx, ..high.clone()))?));
    let guarded = keys(&mut space.range_guarded(tx, ..=high.clone()).map(|guard| Ok(guard.key()?)))?;
    read.push(format!("{name} range guarded {guarded}"));
    let after = (Excluded(low), Unbounded::<Prefix<Key>>);
    read.push(format!("{name} range after {}", all(&mut space.range(tx, after).take(2))?));
    let between = (Included(Prefix::new(2u32)), Excluded(Prefix::new(3u32)));
    read.push(format!("{name} range between {}", all(&mut space.range(tx, between).rev())?));
    Ok(read)
}

/// Every read of every space through `tx`, written down in order
fn transcript(db: &kerros::Database<Store>, tx: &impl Readable) -> Result<Vec<String>> {
    let test = &db.test;
    let mut read = rows("notes", &test.notes, tx)?;
    read.extend(rows("bytes", &test.bytes, tx)?);
    read.extend(rows("aliases", &test.aliases, tx)?);
    read.extend(rows("own notes", &test.own_notes, tx)?);
    read.extend(rows("own bytes", &test.own_bytes, tx)?);
    read.extend(rows("own aliases", &test.own_aliases, tx)?);
    for query in ["apple", "banana cherry", "cher", "nothing"] {
        let found: Vec<u32> = test.search.search(tx, query)?.iter().map(|key| key.get()).collect();
        read.push(format!("search {query:?} {found:?}"));
    }
    let (blobs, originals) = (Variant::new("blobs"), Variant::new("originals"));
    for number in 0..4u32 {
        // A reader holds no snapshot, so a blob removed since the snapshot fails to read, and that's written down too
        let bytes = test.blobs.read_all(tx, number).map_err(|error| error.to_string());
        let blob = (test.blobs.contains_key(tx, number)?, test.blobs.size_of(tx, number)?, bytes);
        read.push(format!("blob {number} {blob:?}"));
        let mut chunks = Vec::new();
        if let Some(mut reader) = test.blobs.reader(tx, number)? {
            loop {
                match reader.next_chunk() {
                    Ok(Some(chunk)) => chunks.push(Ok(chunk.len())),
                    Ok(None) => break,
                    Err(error) => {
                        chunks.push(Err(error.to_string()));
                        break;
                    }
                }
            }
        }
        read.push(format!("blob {number} chunks {chunks:?}"));
        let holds: Vec<(u16, Vec<u8>)> =
            test.files.holds(tx, number)?.into_iter().map(|(holder, reasons)| (holder.get(), reasons)).collect();
        let sizes = (test.files.size_of(tx, number, blobs)?, test.files.size_of(tx, number, originals)?);
        let readable = test.files.reader(tx, number, blobs)?.map(|reader| reader.total_len());
        read.push(format!("file {number} {holds:?} {sizes:?} {readable:?}"));
    }
    for holder in 0..3u16 {
        let held: Vec<(u32, Vec<u8>)> =
            test.files.held_by(tx, holder)?.into_iter().map(|(key, reasons)| (key.get(), reasons)).collect();
        read.push(format!("held by {holder} {held:?}"));
    }
    Ok(read)
}

fn note(text: &str) -> NoteV1 {
    NoteV1 {
        text: text.to_owned(),
    }
}

fn contact(id: u32) -> ContactKeyV1 {
    ContactKeyV1 {
        id,
    }
}

/// Writes `text` under `key` in every space of rows
fn put(db: &kerros::Database<Store>, tx: &mut kerros::OptimisticWriteTx, key: &Key, text: &str, id: u32) -> Result<()> {
    let test = &db.test;
    for notes in [&test.notes, &test.own_notes] {
        notes.insert(tx, key.clone(), note(text))?;
    }
    for bytes in [&test.bytes, &test.own_bytes] {
        bytes.insert(tx, key.clone(), Slice::from(text.as_bytes()))?;
    }
    for aliases in [&test.aliases, &test.own_aliases] {
        aliases.insert(tx, key.clone(), contact(id))?;
    }
    Ok(())
}

/// Commits a row under every key of contacts 1 to 3, two documents, a blob and a held blob
fn committed(db: &kerros::Database<Store>) -> Result<()> {
    let test = &db.test;
    let blob = test.blobs.stage(&[1; 70_000], ChunkSize::MIN)?;
    let file = test.files.stage(Variant::new("blobs"), b"file", ChunkSize::MIN)?;
    let mut tx = BlobWriteTx::new(db.write_tx()?);
    for contact in 1..=3u32 {
        for at in 0..3u64 {
            put(db, &mut tx, &key(contact, at), &format!("committed {contact}/{at}"), contact * 10 + at as u32)?;
        }
    }
    test.search.index_document(&mut tx, 1, "apple banana")?;
    test.search.index_document(&mut tx, 2, "banana cherry")?;
    test.blobs.commit(&mut tx, 1, &blob)?;
    test.files.commit_held(&mut tx, 1, &[&file], 1, 7)?;
    Ok(tx.commit()??)
}

/// A transaction that changes something in every space and hasn't committed: rows added, replaced and removed, a
/// document added and one removed, a blob committed and another removed, and a hold added and another released
fn changed(db: &kerros::Database<Store>) -> Result<BlobWriteTx> {
    let test = &db.test;
    let blob = test.blobs.stage(b"uncommitted", ChunkSize::MIN)?;
    let file = test.files.stage(Variant::new("originals"), b"original", ChunkSize::MIN)?;
    let mut tx = BlobWriteTx::new(db.write_tx()?);
    put(db, &mut tx, &key(2, 5), "added", 99)?;
    put(db, &mut tx, &key(1, 1), "replaced", 98)?;
    let (notes, own_notes, bytes, own_bytes, aliases, own_aliases) =
        (&test.notes, &test.own_notes, &test.bytes, &test.own_bytes, &test.aliases, &test.own_aliases);
    notes.remove(&mut tx, key(3, 0));
    own_notes.remove(&mut tx, key(3, 0));
    bytes.remove(&mut tx, key(3, 0));
    own_bytes.remove(&mut tx, key(3, 0));
    aliases.remove(&mut tx, key(3, 0));
    own_aliases.remove(&mut tx, key(3, 0));
    test.search.index_document(&mut tx, 3, "cherry apple")?;
    test.search.remove_document(&mut tx, 1)?;
    test.blobs.commit(&mut tx, 2, &blob)?;
    test.blobs.remove(&mut tx, 1)?;
    test.files.commit_held(&mut tx, 2, &[&file], 2, 8)?;
    assert!(test.files.hold(&mut tx, 1, 2, 9)?);
    test.files.release(&mut tx, 1, 1, &7)?;
    Ok(tx)
}

#[test]
fn a_wrapped_write_transaction_reads_every_space_as_the_transaction_does() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    committed(&db)?;
    let latest = transcript(&db, &NoTx)?;
    let tx = changed(&db)?;
    let inside = transcript(&db, &*tx)?;
    assert_ne!(inside, latest, "the transaction reads its own uncommitted writes, so the comparison sees something");

    let blob_tx = transcript(&db, &tx)?;
    assert_eq!(blob_tx, inside, "a blob transaction reads as the transaction it holds");
    let wrapped = Wrapped(tx);
    assert_eq!(transcript(&db, &wrapped)?, inside, "a wrapper reads as the transaction it wraps");
    let twice = Wrapped(wrapped);
    assert_eq!(transcript(&db, &twice)?, inside, "and so does a wrapper of a wrapper");
    assert_eq!(transcript(&db, &NoTx)?, latest, "while nothing outside sees the writes");

    let Wrapped(Wrapped(tx)) = twice;
    tx.commit()??;
    assert_eq!(transcript(&db, &NoTx)?, inside, "and once it commits, everything reads as it did inside");
    Ok(())
}

#[test]
fn a_wrapped_snapshot_reads_every_space_as_the_snapshot_does_after_later_commits() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    committed(&db)?;
    let snapshot = Wrapped(db.read_tx());
    let before = transcript(&db, &snapshot.0)?;
    assert_eq!(transcript(&db, &snapshot)?, before);

    changed(&db)?.commit()??;
    let latest = transcript(&db, &NoTx)?;
    assert_ne!(latest, before, "the commit changed what reads see now");
    let after = transcript(&db, &snapshot.0)?;
    assert_eq!(transcript(&db, &snapshot)?, after, "the wrapper reads as the snapshot, not the latest data");
    // A streaming reader holds no snapshot, so it can't read the chunks of blob 1, which the commit removed
    let kept =
        |read: Vec<String>| -> Vec<String> { read.into_iter().filter(|line| !line.starts_with("blob 1 chunks ")).collect() };
    assert_eq!(kept(after), kept(before), "the snapshot still reads as it was");
    assert_eq!(transcript(&db, &Wrapped(Wrapped(db.read_tx())))?, latest, "a snapshot taken after reads the commit");
    Ok(())
}

#[test]
fn regression_a_snapshot_reads_the_bytes_of_a_blob_it_still_holds_once_a_later_commit_removes_it() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    committed(&db)?;
    let blobs = &db.test.blobs;
    let snapshot = db.read_tx();
    let mut tx = db.write_tx()?;
    assert!(blobs.remove(&mut tx, 1)?);
    tx.commit()??;
    assert!(!blobs.contains_key(&NoTx, 1)?);
    assert_eq!(
        (blobs.contains_key(&snapshot, 1)?, blobs.size_of(&snapshot, 1)?),
        (true, Some(70_000)),
        "the snapshot holds it"
    );
    let bytes = blobs.read_all(&snapshot, 1).map_err(|error| error.to_string());
    assert_eq!(bytes.map(|bytes| bytes.map(|bytes| bytes.len())), Ok(Some(70_000)), "so it reads its bytes too");
    Ok(())
}

#[test]
fn a_wrapped_no_tx_reads_every_space_as_no_tx_does() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    assert_eq!(transcript(&db, &Wrapped(NoTx))?, transcript(&db, &NoTx)?, "an empty store");
    committed(&db)?;
    let latest = transcript(&db, &NoTx)?;
    assert_eq!(transcript(&db, &Wrapped(NoTx))?, latest);
    changed(&db)?.commit()??;
    assert_eq!(transcript(&db, &Wrapped(NoTx))?, transcript(&db, &NoTx)?, "it reads the latest, as `NoTx` does");
    assert_ne!(transcript(&db, &NoTx)?, latest);
    Ok(())
}
