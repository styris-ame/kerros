//! `Handle` and `close`: a store keeping only a handle reads, writes and persists, every clone is one database, and
//! `close` reports the work still holding the database while it's open
//!
//! What a handle persists is checked through a real crash in a child, so a sync that didn't reach the disk shows.

use std::time::{Duration, Instant};

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::overseer::{request, shown};
use kerros::testkit::world::{Solo, chunks};
use kerros::testkit::{CrashPoint, TempStore, die_creating_a_store};
use kerros::{BlobWriteTx, ChunkSize, Database, Handle, LargeBlobSpace, NoTx, PersistMode, Slice, SpaceGroup, StoreSpace};

type Notes = StoreSpace<u32, Slice>;

#[derive(SpaceGroup)]
struct Spaces {
    notes: Notes,
    #[space(options = chunks())]
    blobs: LargeBlobSpace<u32>,
}

type Store = Solo<Spaces>;

/// A store as an app keeps one: a handle, and the spaces it uses
struct NoteStore {
    handle: Handle,
    notes: Notes,
}

impl NoteStore {
    fn of(db: &Database<Store>) -> Self {
        Self {
            handle: db.handle(),
            notes: db.test.notes.clone(),
        }
    }

    fn write(&self, key: u32, text: &str) -> Result<()> {
        let mut tx = self.handle.write_tx()?;
        self.notes.insert(&mut tx, key, Slice::from(text.as_bytes()))?;
        Ok(tx.commit()??)
    }

    fn read(&self, key: u32) -> Result<Option<Vec<u8>>> {
        Ok(self.notes.get(&self.handle.read_tx(), key)?.map(|value| value.to_vec()))
    }
}

fn note(text: &str) -> Option<Vec<u8>> {
    Some(text.as_bytes().to_vec())
}

#[test]
fn a_store_holding_only_a_handle_writes_reads_and_persists_once_the_database_is_dropped() -> Result<()> {
    let store = TempStore::new()?;
    let notes = NoteStore::of(&store.open::<Store>()?);
    notes.write(1, "kept by the handle")?;
    assert_eq!(notes.read(1)?, note("kept by the handle"));
    let snapshot = notes.handle.read_tx();
    notes.write(2, "after the snapshot")?;
    assert_eq!(notes.notes.get(&snapshot, 2)?, None, "a snapshot from the handle is a snapshot");
    notes.handle.persist(PersistMode::SyncAll)?;

    let error = format!("{:#}", store.open::<Store>().err().expect("the handle still holds the store open"));
    assert!(error.contains("Locked"), "{error}");

    drop((snapshot, notes));
    store.with::<Store, _>(|db| {
        let _: () = assert_eq!(db.test.notes.len(&NoTx)?, 2, "dropping the last handle lets the store go");
        Ok(())
    })
}

/// Commits a note through one handle, syncs through a clone of another, and dies
fn commit_sync_and_die(store: &TempStore) -> Result<()> {
    let db = store.open::<Store>()?;
    let (writer, syncer) = (NoteStore::of(&db), db.clone().handle().clone());
    drop(db);
    writer.write(7, "synced by a clone")?;
    syncer.persist(PersistMode::SyncAll)?;
    die_creating_a_store()
}

#[test]
fn what_one_handle_commits_another_clone_persists_through_a_crash() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Store>()?);
    store.crash(commit_sync_and_die, CrashPoint::Created, 1)?;
    store.with::<Store, _>(|db| {
        assert_eq!(db.test.notes.get(&NoTx, 7)?.as_deref(), Some(&b"synced by a clone"[..]));
        Ok(())
    })
}

#[test]
fn every_clone_of_a_database_and_its_handles_is_one_database() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    let copy = db.clone();
    let (first, second, third) = (db.handle(), db.handle().clone(), copy.handle());
    let notes = &db.test.notes;

    let mut tx = first.write_tx()?;
    notes.insert(&mut tx, 1, Slice::from(&b"one"[..]))?;
    tx.commit()??;
    for (what, snapshot) in [("a clone", second.read_tx()), ("another database's", third.read_tx()), ("the copy", copy.read_tx())]
    {
        assert!(copy.test.notes.contains_key(&snapshot, 1)?, "{what} sees the commit");
    }

    let before = third.read_tx();
    let mut tx = second.write_tx()?;
    notes.insert(&mut tx, 2, Slice::from(&b"two"[..]))?;
    tx.commit()??;
    assert!(!notes.contains_key(&before, 2)?, "a snapshot through one clone is from before a commit through another");
    assert!(notes.contains_key(&first.read_tx(), 2)?);

    // Two transactions reading and writing the same row through two clones conflict, as they would through one
    let (mut left, mut right) = (first.write_tx()?, third.write_tx()?);
    for (tx, text) in [(&mut left, "left"), (&mut right, "right")] {
        let seen = notes.get(&*tx, 1)?;
        assert_eq!(seen.as_deref(), Some(&b"one"[..]));
        notes.insert(tx, 1, Slice::from(text.as_bytes()))?;
    }
    left.commit()??;
    assert!(right.commit()?.is_err(), "the second commit conflicts, since both share one database's transactions");
    assert_eq!(notes.get(&NoTx, 1)?.as_deref(), Some(&b"left"[..]));
    Ok(())
}

#[test]
fn close_with_nothing_open_returns_at_once_and_again() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    let started = Instant::now();
    assert_eq!(db.close(Duration::from_secs(30)), Ok(()));
    assert_eq!(db.close(Duration::from_secs(30)), Ok(()), "closing again is fine");
    assert!(started.elapsed() < Duration::from_secs(5), "nothing held it, so it didn't wait: {:?}", started.elapsed());
    Ok(())
}

#[test]
fn close_refuses_while_a_blob_transaction_is_open_and_stops_its_blobs_from_landing() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    let blobs = &db.test.blobs;
    let (staged, other) = (blobs.stage(b"in flight", ChunkSize::MIN)?, blobs.stage(b"never", ChunkSize::MIN)?);
    let mut tx = BlobWriteTx::new(db.write_tx()?);
    assert!(blobs.commit(&mut tx, 1, &staged)?);
    drop(staged);

    let still = db.close(Duration::from_millis(100)).expect_err("a transaction holds a staged blob, and so does `other`");
    assert_eq!((still.blob_uploads, still.overseer_requests), (2, 0));
    assert_eq!(still.to_string(), "database closed with 2 blob uploads and 0 Overseer requests still holding its handles");

    let refused = blobs.commit(&mut tx, 2, &other).expect_err("no staged blob is committed once it's closed");
    assert_eq!(refused.to_string(), "The database is closed");
    assert!(blobs.stage(b"late", ChunkSize::MIN).is_err(), "nor staged");
    assert!(blobs.writer(ChunkSize::MIN).is_err(), "nor written");
    drop((tx, other));
    assert_eq!(db.close(Duration::from_millis(100)), Ok(()), "with the transaction and the blob dropped, nothing holds it");
    drop(db);
    store.with::<Store, _>(|db| {
        let _: () = assert!(!db.test.blobs.contains_key(&NoTx, 2)?);
        Ok(())
    })
}

#[test]
fn close_waits_for_a_blob_transaction_that_ends_within_its_timeout() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    let blobs = &db.test.blobs;
    let staged = blobs.stage(b"in flight", ChunkSize::MIN)?;
    let mut tx = BlobWriteTx::new(db.write_tx()?);
    blobs.commit(&mut tx, 1, &staged)?;
    drop(staged);
    let started = Instant::now();
    let committer = std::thread::spawn(move || -> Result<()> {
        std::thread::sleep(Duration::from_millis(300));
        Ok(tx.commit()??)
    });
    assert_eq!(db.close(Duration::from_secs(60)), Ok(()));
    assert!(started.elapsed() >= Duration::from_millis(300), "it waited for the transaction: {:?}", started.elapsed());
    committer.join().expect("the committer doesn't panic")?;
    assert_eq!(blobs.read_all(&NoTx, 1)?.as_deref(), Some(&b"in flight"[..]), "which landed before close returned");
    Ok(())
}

#[test]
fn close_refuses_while_a_blob_writer_is_open_and_its_writes_fail_after() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    let mut writer = db.test.blobs.writer(ChunkSize::MIN)?;
    writer.write(b"half")?;
    let still = db.close(Duration::from_millis(100)).expect_err("the writer holds it");
    assert_eq!(still.blob_uploads, 1);
    assert!(writer.write(b" and the rest").is_err(), "a live writer's writes fail once it's closed");
    drop(writer);
    assert_eq!(db.close(Duration::from_millis(100)), Ok(()));
    Ok(())
}

#[test]
fn close_through_one_clone_closes_every_clone_and_its_overseer() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Store>()?;
    let copy = db.clone();
    let overseer = kerros::overseer::Overseer::builder(&db).build()?;
    let held = request(&overseer).map_err(anyhow::Error::msg)?;
    let still = copy.close(Duration::from_millis(100)).expect_err("a request is in flight");
    assert_eq!((still.blob_uploads, still.overseer_requests), (0, 1));
    assert_eq!(request(&overseer).err().as_deref(), Some("unavailable"), "new requests are turned away");
    assert!(shown(&overseer).is_err());
    assert!(db.test.blobs.stage(b"late", ChunkSize::MIN).is_err(), "the original is closed too");
    drop(held);
    assert_eq!(db.close(Duration::from_millis(100)), Ok(()));
    Ok(())
}
