//! An app's whole use of a store through kerros alone, as this repository's apps use theirs: it names no fjall type, and
//! nothing of kerros but what its root re-exports, its prelude and Overseer
//!
//! Its stores keep a `Handle` and the spaces they use, write through a transaction type of the app's own, and do what
//! the apps' stores do: records with indexes and aliases, prefix pages, updates, search, blobs uploaded in parts, held
//! blobs, rebuilds, conflicts retried, backups restored, and a close for a swap.

use std::ops::{Deref, DerefMut};
use std::time::Duration;

use anyhow::{Result, bail};
use easy_rkyv::{TrustedRkyv, TrustedRkyvImpl};
use kerros::overseer::Overseer;
use kerros::prelude::*;
use kerros::{
    AliasSpace, AsReadable, BackupProgress, BackupSettings, BlobOptions, BlobTx, ChunkSize, Conflict, Database, DatabaseConfig,
    Dedicated, FjallError, FjallResult, Handle, HeldBlobOptions, HeldBlobSpace, KeyPrefix, LargeBlobSpace, NoTx,
    OptimisticWriteTx, PersistMode, Prefix, Readable, RkyvSpace, RkyvValue, Schema, SearchSpace, Slice, Slot, Snapshot,
    SpaceGroup, SpaceKey, StagedBlob, StoreSpace, ToKeySlice, Variant, list_backups,
};
use migrateable::HashedTypeDef;

#[derive(
    storekey::Encode,
    storekey::BorrowDecode,
    SpaceKey,
    HashedTypeDef,
    zerompk::ToMessagePack,
    zerompk::FromMessagePack,
    specta::Type,
    Clone,
    Debug,
    PartialEq,
    Eq,
)]
struct NoteKey {
    contact: u32,
    at: u64,
}

#[derive(
    storekey::Encode,
    storekey::BorrowDecode,
    SpaceKey,
    HashedTypeDef,
    zerompk::ToMessagePack,
    zerompk::FromMessagePack,
    specta::Type,
    Clone,
    Debug,
    PartialEq,
    Eq,
)]
struct TitleKey {
    title: String,
}

fn title(title: &str) -> TitleKey {
    TitleKey {
        title: title.to_owned(),
    }
}

#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    HashedTypeDef,
    zerompk::ToMessagePack,
    zerompk::FromMessagePack,
    specta::Type,
    Clone,
    Debug,
    PartialEq,
)]
struct Note {
    title: String,
    text: String,
    pinned: bool,
}

#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    HashedTypeDef,
    zerompk::ToMessagePack,
    zerompk::FromMessagePack,
    specta::Type,
    Clone,
    Debug,
    PartialEq,
)]
struct Settings {
    page_size: u32,
}

/// What builds the search over notes
struct NoteSearchV1;

impl migrateable::Derivation for NoteSearchV1 {
    const NAME: &'static str = "NoteSearchV1";
    const FINGERPRINT: u128 = 1;
}

/// A key-only index, as the apps keep them
type Index<K> = RkyvSpace<K, ()>;

fn chunks() -> Dedicated {
    Dedicated::new(1024 * 1024).blob(BlobOptions::default())
}

const ORIGINAL: Variant = Variant::new("original");
const PREVIEW: Variant = Variant::new("preview");

fn variants() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![ORIGINAL, PREVIEW],
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
struct NoteSpaces {
    notes: RkyvSpace<NoteKey, Note>,
    pinned: Index<NoteKey>,
    by_title: AliasSpace<TitleKey, NoteKey>,
    settings: Slot<Settings>,
    misc: StoreSpace<u32, Slice>,
    #[space(options = chunks())]
    attachments: LargeBlobSpace<u32>,
    #[space(options = variants())]
    files: HeldBlobSpace<[u8; 16], NoteKey, u8>,
    #[space(derived_by = NoteSearchV1)]
    search: SearchSpace<NoteKey>,
}

#[derive(Schema)]
struct Spaces {
    notes: NoteSpaces,
}

/// The keys under `P`, where the string `P` ends with only has to start theirs, as the apps page titles
struct StartsWith<P>(P);

impl<K, P: KeyPrefix<K>> KeyPrefix<K> for StartsWith<P> {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        self.0.write_prefix(out);
        out.pop();
    }

    fn is_whole_key(&self) -> bool {
        false
    }
}

/// Reads a whole record out of an rkyv space, as the apps' stores do
trait ReadRecord<T: RkyvValue>: ReadSpace<Value = TrustedRkyv<T>> {
    fn read(&self, tx: &impl Readable, key: impl ToKeySlice<Self::Key>) -> Result<Option<T>> {
        self.get(tx, key)?.map(|value| value.deserialize()).transpose()
    }
}

impl<T: RkyvValue, S: ReadSpace<Value = TrustedRkyv<T>>> ReadRecord<T> for S {}

/// A transaction of the app's own: it reads through the one it wraps, writes through it by `DerefMut`, keeps the blobs
/// it commits, and refuses to commit once the app is going down
struct AppTransaction {
    tx: OptimisticWriteTx,
    staged: Vec<StagedBlob>,
    dead: bool,
}

impl AppTransaction {
    fn new(handle: &Handle, durability: PersistMode) -> FjallResult<Self> {
        Ok(Self {
            tx: handle.write_tx()?.durability(Some(durability)),
            staged: Vec::new(),
            dead: false,
        })
    }

    fn commit(self) -> FjallResult<Result<(), Conflict>> {
        if self.dead {
            return Err(FjallError::Poisoned);
        }
        self.tx.commit()
    }
}

impl Deref for AppTransaction {
    type Target = OptimisticWriteTx;

    fn deref(&self) -> &OptimisticWriteTx {
        &self.tx
    }
}

impl DerefMut for AppTransaction {
    fn deref_mut(&mut self) -> &mut OptimisticWriteTx {
        &mut self.tx
    }
}

impl AsReadable for AppTransaction {
    type Inner = OptimisticWriteTx;

    fn readable(&self) -> &OptimisticWriteTx {
        &self.tx
    }
}

impl BlobTx for AppTransaction {
    fn keep_staged(&mut self, blob: StagedBlob) {
        self.staged.push(blob);
    }
}

/// A store as the apps keep one: a handle for its transactions, and the spaces it uses
struct NoteStore {
    handle: Handle,
    spaces: NoteSpaces,
}

impl NoteStore {
    fn of(db: &Database<Spaces>) -> Self {
        let spaces = &db.notes;
        Self {
            handle: db.handle(),
            spaces: NoteSpaces {
                notes: spaces.notes.clone(),
                pinned: spaces.pinned.clone(),
                by_title: spaces.by_title.clone(),
                settings: spaces.settings.clone(),
                misc: spaces.misc.clone(),
                attachments: spaces.attachments.clone(),
                files: spaces.files.clone(),
                search: spaces.search.clone(),
            },
        }
    }

    fn begin(&self) -> FjallResult<AppTransaction> {
        AppTransaction::new(&self.handle, PersistMode::Buffer)
    }

    fn snapshot(&self) -> Snapshot {
        self.handle.read_tx()
    }

    /// Adds a note with its title alias, its pin and its search document
    fn add(&self, tx: &mut AppTransaction, key: &NoteKey, note: &Note) -> Result<()> {
        let spaces = &self.spaces;
        spaces.notes.insert(tx, key.clone(), note)?;
        spaces.by_title.insert(tx, title(&note.title), key.clone())?;
        if note.pinned {
            spaces.pinned.insert(tx, key.clone(), ())?;
        }
        spaces.search.index_document(tx, key.clone(), &format!("{} {}", note.title, note.text))
    }

    /// Flips a note's pin, keeping the index in step, and returns whether it's pinned now
    fn toggle_pin(&self, tx: &mut AppTransaction, key: &NoteKey) -> Result<bool> {
        let toggled = self.spaces.notes.update_fetch(tx, key.clone(), |note| {
            let mut note: Note = note?.deserialize().ok()?;
            note.pinned = !note.pinned;
            Some(note)
        })?;
        let pinned = toggled.map(|note| note.deserialize()).transpose()?.is_some_and(|note| note.pinned);
        match pinned {
            true => self.spaces.pinned.insert(tx, key.clone(), ())?,
            false => self.spaces.pinned.remove(tx, key.clone()),
        }
        Ok(pinned)
    }

    /// Takes a note out with everything it holds
    fn remove(&self, tx: &mut AppTransaction, key: &NoteKey) -> Result<Option<Note>> {
        let spaces = &self.spaces;
        let Some(note) = spaces.notes.take(tx, key.clone())? else {
            return Ok(None);
        };
        let note = note.deserialize()?;
        spaces.by_title.remove(tx, title(&note.title));
        spaces.pinned.remove(tx, key.clone());
        spaces.search.remove_document(tx, key.clone())?;
        spaces.files.release_all(tx, key.clone())?;
        Ok(Some(note))
    }

    /// The titles starting with `start`, in order
    fn titles(&self, tx: &impl Readable, start: &str) -> Result<Vec<String>> {
        let keys = self.spaces.by_title.iter_keys_prefixed(tx, StartsWith(Prefix::new(start.to_owned())));
        keys.map(|key| Ok(key?.get().title)).collect()
    }

    /// A page of a contact's notes, newest first, after the note `after` when it's given
    fn page(&self, tx: &impl Readable, contact: u32, after: Option<&NoteKey>, size: usize) -> Result<Vec<u64>> {
        let notes = &self.spaces.notes;
        let keys: Vec<Result<SpaceKey<NoteKey>>> = match after {
            None => notes.iter_keys_prefixed(tx, Prefix::new(contact)).rev().take(size).collect(),
            Some(after) => notes.range_keys(tx, Prefix::new(contact)..Prefix::new(after.clone())).rev().take(size).collect(),
        };
        keys.into_iter().map(|key| Ok(key?.get().at)).collect()
    }
}

fn note(title: &str, text: &str, pinned: bool) -> Note {
    Note {
        title: title.to_owned(),
        text: text.to_owned(),
        pinned,
    }
}

fn key(contact: u32, at: u64) -> NoteKey {
    NoteKey {
        contact,
        at,
    }
}

/// A fresh folder of the app's own, with a backup path
struct Folder {
    root: tempfile::TempDir,
}

impl Folder {
    fn new() -> Result<Self> {
        Ok(Self {
            root: tempfile::tempdir()?,
        })
    }

    fn config(&self) -> DatabaseConfig {
        let settings = BackupSettings::new(self.root.path().join("backups"), 3, 0);
        DatabaseConfig::new(self.root.path().join("store")).backup(&settings)
    }

    fn open(&self) -> Result<Database<Spaces>> {
        Database::open(self.config())
    }
}

#[test]
fn an_apps_store_keeps_records_with_their_indexes_through_its_own_transactions() -> Result<()> {
    let folder = Folder::new()?;
    let db = folder.open()?;
    let store = NoteStore::of(&db);
    let mut tx = store.begin()?;
    for (at, title, pinned) in [(1, "Groceries", false), (2, "Grant draft", true), (3, "Gym", false), (4, "Taxes", true)] {
        store.add(&mut tx, &key(7, at), &note(title, &format!("about {}", title.to_lowercase()), pinned))?;
    }
    store.add(&mut tx, &key(8, 1), &note("Other", "someone else's", false))?;
    store.spaces.settings.set(
        &mut tx,
        Settings {
            page_size: 2,
        },
    )?;
    assert_eq!(store.titles(&tx, "Gr")?, ["Grant draft", "Groceries"], "the app's transaction reads its own writes");
    tx.commit()??;

    let snapshot = store.snapshot();
    assert_eq!(store.spaces.settings.read(&snapshot)?.map(|settings| settings.page_size), Some(2));
    assert_eq!(store.titles(&snapshot, "G")?, ["Grant draft", "Groceries", "Gym"]);
    assert_eq!(store.page(&snapshot, 7, None, 2)?, [4, 3], "newest first");
    assert_eq!(store.page(&snapshot, 7, Some(&key(7, 3)), 2)?, [2, 1], "and the next page after the last one shown");
    let pinned: Vec<u64> = store.spaces.pinned.iter_keys(&snapshot).map(|key| Ok(key?.get().at)).collect::<Result<_>>()?;
    assert_eq!(pinned, [2, 4]);
    let found: Vec<u64> = store.spaces.search.search(&snapshot, "groceries")?.iter().map(|key| key.get().at).collect();
    assert_eq!(found, [1]);

    let mut tx = store.begin()?;
    assert!(store.toggle_pin(&mut tx, &key(7, 1))?);
    assert!(!store.toggle_pin(&mut tx, &key(7, 4))?);
    let removed = store.remove(&mut tx, &key(7, 3))?;
    assert_eq!(removed.map(|note| note.title), Some("Gym".to_owned()));
    assert_eq!(store.spaces.notes.remove_prefixed(&mut tx, Prefix::new(8u32))?, 1);
    store.spaces.misc.insert(&mut tx, 1, Slice::from(&b"raw bytes"[..]))?;
    tx.commit()??;

    let snapshot = store.snapshot();
    let pinned: Vec<u64> = store.spaces.pinned.iter_keys(&snapshot).map(|key| Ok(key?.get().at)).collect::<Result<_>>()?;
    assert_eq!(pinned, [1, 2]);
    assert_eq!(store.titles(&snapshot, "G")?, ["Grant draft", "Groceries"]);
    assert!(store.spaces.search.search(&snapshot, "gym")?.is_empty());
    assert!(!store.spaces.notes.contains_prefixed(&snapshot, Prefix::new(8u32))?);
    assert_eq!(store.spaces.notes.read(&snapshot, key(7, 1))?.map(|note| note.pinned), Some(true));
    assert_eq!(store.spaces.misc.get(&NoTx, 1)?.as_deref(), Some(&b"raw bytes"[..]));
    db.persist(PersistMode::SyncAll)?;
    Ok(())
}

#[test]
fn an_apps_blobs_upload_in_parts_and_live_as_long_as_their_holds() -> Result<()> {
    let folder = Folder::new()?;
    let db = folder.open()?;
    let store = NoteStore::of(&db);
    let attachments = &store.spaces.attachments;

    let mut partial = attachments.start_partial(ChunkSize::MIN)?;
    for chunk in [&[1u8; 65_536][..], &[2u8; 100][..]] {
        assert!(attachments.append_partial(&mut partial, chunk)?);
    }
    let staged = attachments.finish_partial(partial)?.expect("the upload finishes");
    let abandoned = attachments.start_partial(ChunkSize::MIN)?;
    attachments.discard_partial(abandoned)?;
    let mut tx = store.begin()?;
    assert!(attachments.commit(&mut tx, 1, &staged)?);
    tx.commit()??;
    assert_eq!(attachments.size_of(&NoTx, 1)?, Some(65_636));
    let mut reader = attachments.reader(&NoTx, 1)?.expect("the blob landed");
    let mut read = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        read.extend_from_slice(&chunk);
    }
    assert_eq!((read.len(), read[0], read[65_536]), (65_636, 1, 2));

    let files = &store.spaces.files;
    let staged = [files.stage(ORIGINAL, b"original", ChunkSize::MIN)?, files.stage(PREVIEW, b"preview", ChunkSize::MIN)?];
    let mut tx = store.begin()?;
    store.add(&mut tx, &key(1, 1), &note("Scan", "a scan", false))?;
    store.add(&mut tx, &key(1, 2), &note("Copy", "a copy", false))?;
    assert!(files.commit_held(&mut tx, [9; 16], &[&staged[0], &staged[1]], key(1, 1), 1)?);
    assert!(files.hold(&mut tx, [9; 16], key(1, 2), 1)?);
    assert!(files.rehold(&mut tx, [9; 16], key(1, 2), &1, 2)?);
    tx.commit()??;
    let holders: Vec<(u64, Vec<u8>)> =
        files.holds(&NoTx, [9; 16])?.into_iter().map(|(holder, reasons)| (holder.get().at, reasons)).collect();
    assert_eq!(holders, [(1, vec![1]), (2, vec![2])]);
    assert_eq!(files.held_by(&NoTx, key(1, 2))?.len(), 1);

    let mut tx = store.begin()?;
    store.remove(&mut tx, &key(1, 1))?;
    tx.commit()??;
    assert_eq!(files.size_of(&NoTx, [9; 16], PREVIEW)?, Some(7), "another note still holds it");
    let mut tx = store.begin()?;
    assert!(files.release(&mut tx, [9; 16], key(1, 2), &2)?);
    tx.commit()??;
    assert_eq!(files.size_of(&NoTx, [9; 16], ORIGINAL)?, None, "with its last hold gone, the blob goes");
    Ok(())
}

/// Starts every rebuild the store owes in the app's own transaction, as the apps' rebuild registries do
fn reconcile(db: &Database<Spaces>, store: &NoteStore) -> Result<Vec<String>> {
    let owed = db.pending_rebuilds()?;
    if let Some(unknown) = owed.iter().find(|name| name.as_str() != "NoteSearchV1") {
        bail!("The store needs {unknown} to rebuild some of its spaces, but no rebuild by that name is registered");
    }
    let mut tx = store.begin()?;
    for derivation in &owed {
        db.clear_pending_rebuild(&mut tx, derivation);
    }
    tx.commit()??;
    Ok(owed)
}

#[test]
fn an_app_starts_its_rebuilds_and_retries_a_conflict() -> Result<()> {
    let folder = Folder::new()?;
    let db = folder.open()?;
    let store = NoteStore::of(&db);
    assert_eq!(reconcile(&db, &store)?, ["NoteSearchV1"], "a new derived space owes its rebuild");
    assert!(reconcile(&db, &store)?.is_empty());

    let mut first = store.begin()?;
    let mut second = store.begin()?;
    for tx in [&mut first, &mut second] {
        let count = store.spaces.misc.get(&*tx, 0)?.map_or(0, |count| count[0]);
        store.spaces.misc.insert(tx, 0, Slice::from(&[count + 1][..]))?;
    }
    first.commit()??;
    let conflict: Result<(), Conflict> = second.commit()?;
    assert!(conflict.is_err(), "the second write read what the first changed");
    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut tx = store.begin()?;
        let count = store.spaces.misc.get(&tx, 0)?.map_or(0, |count| count[0]);
        store.spaces.misc.insert(&mut tx, 0, Slice::from(&[count + 1][..]))?;
        if tx.commit()?.is_ok() {
            break;
        }
    }
    assert_eq!((attempts, store.spaces.misc.get(&NoTx, 0)?.map(|count| count[0])), (1, Some(2)));

    let mut dead = store.begin()?;
    dead.dead = true;
    assert!(matches!(dead.commit(), Err(FjallError::Poisoned)), "the app refuses a commit the way a poisoned store would");
    let mut durable = AppTransaction::new(&store.handle, PersistMode::SyncAll)?;
    store.spaces.misc.insert(&mut durable, 5, Slice::from(&b"synced"[..]))?;
    durable.commit()??;
    Ok(())
}

#[test]
fn an_app_backs_up_closes_for_a_swap_and_restores_its_store() -> Result<()> {
    let folder = Folder::new()?;
    let db = folder.open()?;
    let store = NoteStore::of(&db);
    let mut tx = store.begin()?;
    store.add(&mut tx, &key(1, 1), &note("Kept", "through a restore", true))?;
    tx.commit()??;
    let staged = store.spaces.attachments.stage(b"minutes", ChunkSize::MIN)?;
    let mut tx = store.begin()?;
    store.spaces.attachments.commit(&mut tx, 1, &staged)?;
    tx.commit()??;
    drop(staged);
    store.handle.persist(PersistMode::SyncAll)?;

    let overseer = Overseer::builder(&db)
        .policy(&db.notes.by_title, |policy| policy.targets(&db.notes.notes))
        .policy(&db.notes.settings, |policy| policy.read_only("set in the app"))
        .build()?;
    let work = folder.root.path().join("work");
    let (staging, archive) = (work.join("staging"), work.join("archive"));
    std::fs::create_dir_all(&staging)?;
    std::fs::create_dir_all(&archive)?;
    let name = db.create_backup(&staging, &archive, &BackupProgress::default())?;
    let backups = db.backup_settings().path();
    let listed: Vec<String> = list_backups(&backups)?.into_iter().map(|backup| backup.name).collect();
    assert_eq!(listed, std::slice::from_ref(&name));

    assert_eq!(db.close(Duration::from_secs(5)), Ok(()), "nothing is in flight, so the swap starts at once");
    drop((overseer, store, db));

    let restored = Folder::new()?;
    let archive = std::fs::File::open(backups.join(&name))?;
    tar::Archive::new(zstd::stream::read::Decoder::new(archive)?).unpack(restored.root.path().join("store"))?;
    let db = restored.open()?;
    let store = NoteStore::of(&db);
    assert_eq!(store.titles(&NoTx, "K")?, ["Kept"]);
    assert_eq!(store.spaces.attachments.read_all(&NoTx, 1)?.as_deref(), Some(&b"minutes"[..]));
    assert!(reconcile(&db, &store)?.contains(&"NoteSearchV1".to_owned()), "a restore keeps what was owed");
    Ok(())
}
