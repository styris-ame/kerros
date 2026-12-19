//! `Database::open` and `open_with`: a store opens through either, derefs to its schema, and `on_validated` runs exactly
//! once, after every check and before any write
//!
//! The store's files are taken the moment `on_validated` runs and compared byte for byte with the folder before the
//! open, for every kind of open that goes on to write. Every kind of refusal has to come before it, so it never runs.

#![allow(dead_code, reason = "most groups are only opened, to see when `on_validated` runs")]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Deref;

use anyhow::{Result, bail};
use kerros::prelude::*;
use kerros::testkit::scenarios::seeded_world;
use kerros::testkit::world::{
    AddEmails, ContactKeyV1, ContactNamesV1, ContactSpacesV1, ContactSpacesV2, ContactV2, NameKeyV1, NoteKeyV1, NoteV1, OrgKeyV1,
    OrgSpacesV1, OrgV1, RegionSpacesV1, Solo, TagKeyV1, TagV1, WorldV1, WorldV2, chunks, dedicated,
};
use kerros::testkit::{TempStore, assert_none};
use kerros::{
    AliasSpace, Database, DatabaseConfig, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx, PersistMode, RkyvSpace, Schema,
    SearchSpace, Slice, SpaceGroup, StoreSpace, Variant,
};

type Rows32 = StoreSpace<u32, Slice>;
type Strings = StoreSpace<String, Slice>;

struct IndexV1;

impl migrateable::Derivation for IndexV1 {
    const NAME: &'static str = "IndexV1";
    const FINGERPRINT: u128 = 1;
}

#[derive(SpaceGroup)]
struct Notes {
    notes: Rows32,
    strings: Strings,
}

/// [`Notes`] with a derived index beside it
#[derive(SpaceGroup)]
struct Indexed {
    notes: Rows32,
    strings: Strings,
    #[space(derived_by = IndexV1)]
    index: Rows32,
}

/// [`Indexed`] with its index as another type
#[derive(SpaceGroup)]
struct Reindexed {
    notes: Rows32,
    strings: Strings,
    #[space(derived_by = IndexV1)]
    index: RkyvSpace<u32, u32>,
}

/// [`Notes`] in trees of their own
#[derive(SpaceGroup)]
struct OwnNotes {
    #[space(options = dedicated())]
    notes: Rows32,
    #[space(options = dedicated())]
    strings: Strings,
}

/// [`Notes`] with `notes` as another type
#[derive(SpaceGroup)]
struct Retyped {
    notes: RkyvSpace<u32, u32>,
    strings: Strings,
}

/// [`Notes`] without `strings`
#[derive(SpaceGroup)]
struct NotesAlone {
    notes: Rows32,
}

/// [`Indexed`] with its index declared plain as another type
#[derive(SpaceGroup)]
struct PlainOtherIndex {
    notes: Rows32,
    strings: Strings,
    index: RkyvSpace<u32, u32>,
}

#[derive(SpaceGroup)]
struct DottedVariant {
    notes: Rows32,
    strings: Strings,
    #[space(options = HeldBlobOptions { blobs: vec![Variant::new("a.b")], chunks: chunks() })]
    files: HeldBlobSpace<u32, u32, u32>,
}

/// [`WorldV1`]'s contacts after `AddEmails`, with the derived name index as another type
#[derive(SpaceGroup)]
struct ContactsReindexed {
    contacts: RkyvSpace<ContactKeyV1, ContactV2>,
    #[space(options = dedicated())]
    notes: RkyvSpace<NoteKeyV1, NoteV1>,
    tags: RkyvSpace<TagKeyV1, TagV1>,
    #[space(options = chunks())]
    attachments: LargeBlobSpace<u32>,
    #[space(derived_by = ContactNamesV1)]
    names: RkyvSpace<NameKeyV1, u32>,
    #[space(derived_by = ContactNamesV1)]
    search: SearchSpace<[u8; 16]>,
}

/// [`OrgSpacesV1`] with the logos moved into `shared`
#[derive(SpaceGroup)]
struct OrgsMoved {
    orgs: RkyvSpace<OrgKeyV1, OrgV1>,
    by_name: AliasSpace<String, OrgKeyV1>,
    logos: StoreSpace<OrgKeyV1, Slice>,
}

/// A release after [`WorldV1`] that writes every way an open can: it runs a migration, backed up first, empties a
/// derived space, moves a space and adds a group
#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct Everything {
    contacts: ContactsReindexed,
    orgs: OrgsMoved,
    regions: RegionSpacesV1,
}

/// [`WorldV2`] with `strings` of [`Notes`] beside it in a tree of its own
#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct PendingWithOwnStrings {
    contacts: ContactSpacesV2,
    orgs: OrgSpacesV1,
    test: OwnNotes,
}

/// [`WorldV1`] with [`Notes`] beside it
#[derive(Schema)]
struct WorldWithNotes {
    contacts: ContactSpacesV1,
    orgs: OrgSpacesV1,
    test: Notes,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
struct PendingWithDottedVariant {
    contacts: ContactSpacesV2,
    orgs: OrgSpacesV1,
    test: DottedVariant,
}

/// What `on_validated` saw: how often it ran, and the store's files when it first did
#[derive(Default)]
struct Watched {
    calls: usize,
    files: Option<BTreeMap<String, Vec<u8>>>,
}

/// Opens `store` as `S` through `open_with` and `config`, with an `on_validated` that takes the store's files, and
/// returns `veto` from it when there is one
fn open_watched<S: Schema>(store: &TempStore, config: DatabaseConfig, veto: Option<&str>) -> (Result<Database<S>>, Watched) {
    let watched = RefCell::new(Watched::default());
    let opened = Database::<S>::open_with(config, || {
        let mut watched = watched.borrow_mut();
        watched.calls += 1;
        watched.files = Some(store.files()?);
        match veto {
            Some(veto) => bail!("{veto}"),
            None => Ok(()),
        }
    });
    (opened, watched.into_inner())
}

/// The store's files as a plain open of fjall leaves them, which is how the open under test finds them
fn settled_files(store: &TempStore) -> Result<BTreeMap<String, Vec<u8>>> {
    if store.path().exists() {
        drop(store.raw()?);
    }
    store.files()
}

/// Opens `store` as `S`, checking that `on_validated` ran once, and saw the store's files exactly as they were before
/// the open, and that the open then went on to change them
fn validated_before_any_write<S: Schema>(store: &TempStore, what: &str) -> Result<()> {
    let before = settled_files(store)?;
    let (opened, watched) = open_watched::<S>(store, store.config(), None);
    drop(opened.map_err(|error| error.context(what.to_owned()))?);
    assert_eq!(watched.calls, 1, "{what}: `on_validated` runs exactly once");
    let seen = watched.files.expect("it ran");
    let changed: Vec<&String> = before.keys().chain(seen.keys()).filter(|name| before.get(*name) != seen.get(*name)).collect();
    assert!(changed.is_empty(), "{what}: the open wrote {changed:?} before `on_validated` ran");
    assert_ne!(settled_files(store)?, before, "{what}: the open went on to write, so the comparison saw something");
    Ok(())
}

/// Opens `store` as `S` with `config`, which has to be refused before `on_validated` runs and leave every file as it
/// was, and returns the refusal
fn refused_before_validation<S: Schema>(store: &TempStore, config: DatabaseConfig) -> Result<String> {
    let calls = std::cell::Cell::new(0);
    let refused = store.refused(|| {
        Database::<S>::open_with(config, || {
            calls.set(calls.get() + 1);
            Ok(())
        })
        .map(drop)
    })?;
    assert_eq!(calls.get(), 0, "`on_validated` ran before the open was refused with `{refused}`");
    Ok(refused)
}

fn write_notes(db: &Database<Solo<Notes>>, strings: &[&str]) -> Result<()> {
    let mut tx = db.write_tx()?;
    for number in 0..5u32 {
        db.test.notes.insert(&mut tx, number, Slice::from(&b"note"[..]))?;
    }
    for string in strings {
        db.test.strings.insert(&mut tx, *string, Slice::from(string.as_bytes()))?;
    }
    tx.commit()??;
    Ok(db.persist(PersistMode::SyncAll)?)
}

fn notes(strings: &[&str]) -> Result<TempStore> {
    let store = TempStore::new()?;
    store.with::<Solo<Notes>, _>(|db| write_notes(db, strings))?;
    Ok(store)
}

#[test]
fn open_and_open_with_open_the_same_store_the_same_way() -> Result<()> {
    let (opened, opened_with) = (TempStore::new()?, TempStore::new()?);
    drop(Database::<Solo<Notes>>::open(opened.config())?);
    drop(Database::<Solo<Notes>>::open_with(opened_with.config(), || Ok(()))?);
    assert_eq!(opened.dump()?, opened_with.dump()?, "a fresh store is created alike");

    opened.with::<Solo<Notes>, _>(|db| write_notes(db, &["a"]))?;
    let db = Database::<Solo<Notes>>::open_with(opened.config(), || Ok(()))?;
    assert_eq!(db.test.notes.len(&NoTx)?, 5, "and either opens what the other wrote");
    drop(db);
    drop(Database::<Solo<Indexed>>::open(opened.config())?);
    drop(Database::<Solo<Indexed>>::open_with(opened_with.config(), || Ok(()))?);
    assert_eq!(
        opened.raw()?.meta()?.spaces.keys().collect::<Vec<_>>(),
        opened_with.raw()?.meta()?.spaces.keys().collect::<Vec<_>>()
    );
    assert_none("the audit", &opened.audit()?);
    assert_none("the audit", &opened_with.audit()?);
    Ok(())
}

#[test]
fn a_store_opens_without_a_backup_path_while_nothing_is_pending() -> Result<()> {
    let store = TempStore::new()?;
    drop(Database::<Solo<Notes>>::open(DatabaseConfig::new(store.path()))?);
    drop(Database::<Solo<Indexed>>::open(DatabaseConfig::new(store.path()))?);
    assert!(store.archives()?.is_empty());
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_database_derefs_to_its_schema_and_every_clone_to_the_same_spaces() -> Result<()> {
    let store = notes(&["a"])?;
    let db = store.open::<Solo<Notes>>()?;
    let schema: &Solo<Notes> = &db;
    assert!(std::ptr::eq(schema, db.deref()));
    assert!(std::ptr::eq(&schema.test.notes, &db.test.notes), "`db.test.notes` is the schema's own field");
    let clone = db.clone();
    assert!(std::ptr::eq(clone.deref(), db.deref()), "a clone shares the schema, it doesn't copy it");
    assert_eq!(schema.test.notes.len(&NoTx)?, 5);
    assert_eq!(clone.test.strings.get(&NoTx, "a")?.as_deref(), Some(&b"a"[..]));
    Ok(())
}

#[test]
fn on_validated_runs_once_and_before_any_write_whatever_the_open_goes_on_to_write() -> Result<()> {
    // A fresh store, in a folder plain fjall made
    let store = TempStore::new()?;
    drop(store.plain()?);
    validated_before_any_write::<Solo<Notes>>(&store, "a fresh store")?;

    validated_before_any_write::<Solo<Indexed>>(&notes(&["a"])?, "a new space")?;

    let store = notes(&["a"])?;
    store.with::<Solo<Indexed>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.index.insert(&mut tx, 1, Slice::from(&b"index"[..]))?;
        db.clear_pending_rebuild(&mut tx, "IndexV1");
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    validated_before_any_write::<Solo<Reindexed>>(&store, "a derived space emptied")?;

    validated_before_any_write::<Solo<OwnNotes>>(&notes(&["a"])?, "a move into trees of their own")?;

    let store = seeded_world(20, 3)?;
    let before = store.archives()?;
    let (opened, watched) = open_watched::<WorldV2>(&store, store.config(), None);
    drop(opened?);
    assert_eq!(watched.calls, 1);
    let seen = watched.files.expect("it ran");
    assert!(
        !seen.keys().any(|name| name.starts_with("backups/") && name.len() > "backups/".len()),
        "no backup yet: {:?}",
        seen.keys()
    );
    assert_eq!(before.len() + 1, store.archives()?.len(), "the pre-migration backup came after it");
    validated_before_any_write::<Everything>(&seeded_world(20, 3)?, "a migration, a derived space emptied, a move and a group")
}

#[test]
fn on_validated_runs_once_on_an_open_that_writes_nothing() -> Result<()> {
    let store = notes(&["a"])?;
    let (opened, watched) = open_watched::<Solo<Notes>>(&store, store.config(), None);
    let db = opened?;
    assert_eq!(watched.calls, 1);
    assert_eq!(db.test.notes.len(&NoTx)?, 5);
    Ok(())
}

#[test]
fn an_error_from_on_validated_is_the_opens_and_leaves_every_file_as_it_was() -> Result<()> {
    let veto = "the supervisor rolled back to the build before";
    let fresh = TempStore::new()?;
    drop(fresh.plain()?);
    for (what, store) in [("a fresh store", fresh), ("a store with everything to do", seeded_world(20, 3)?)] {
        let calls = std::cell::Cell::new(0);
        let refused = store.refused(|| {
            Database::<Everything>::open_with(store.config(), || {
                calls.set(calls.get() + 1);
                bail!("{veto}")
            })
            .map(drop)
        })?;
        assert_eq!(refused, veto, "{what}: the open fails with exactly what `on_validated` returned");
        assert_eq!(calls.get(), 1, "{what}");
        assert!(store.archives()?.is_empty(), "{what}: no backup was taken");
    }

    // Once the supervisor lets it through, the same open does everything it held back
    let store = seeded_world(20, 3)?;
    store.refused(|| Database::<Everything>::open_with(store.config(), || bail!("{veto}")).map(drop))?;
    store.with::<Everything, _>(|db| {
        let _: () = assert_eq!(db.contacts.contacts.len(&NoTx)?, 20);
        assert_eq!(db.pending_rebuilds()?, ["ContactNamesV1"]);
        Ok(())
    })?;
    assert_eq!(store.archives()?.len(), 1);
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.spaces["orgs/logos"].tree, "shared");
    assert!(meta.spaces.contains_key("regions/regions"));
    assert_eq!(meta.last_migration.map(|last| last.name), Some("AddEmails".to_owned()));
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn on_validated_never_runs_for_a_store_that_is_refused() -> Result<()> {
    let config = |store: &TempStore| store.config();
    let mut refusals = Vec::new();

    let store = TempStore::new()?;
    store.plain()?.insert("books", b"dune", b"herbert")?;
    refusals.push(("not a kerros store", refused_before_validation::<Solo<Notes>>(&store, config(&store))?));

    let store = TempStore::new()?;
    store.plain()?.insert("meta", b"meta_format", &2u32.to_be_bytes())?;
    refusals.push(("a newer format", refused_before_validation::<Solo<Notes>>(&store, config(&store))?));

    let store = TempStore::new()?;
    store.plain()?.insert("meta", b"next_space_id", &1u32.to_be_bytes())?;
    refusals.push(("meta without a format", refused_before_validation::<Solo<Notes>>(&store, config(&store))?));

    let store = notes(&["a"])?;
    refusals.push(("a space as another type", refused_before_validation::<Solo<Retyped>>(&store, config(&store))?));
    refusals.push(("a space not declared", refused_before_validation::<Solo<NotesAlone>>(&store, config(&store))?));
    refusals.push(("a staging mistake", refused_before_validation::<Solo<DottedVariant>>(&store, config(&store))?));
    drop(store.open::<Solo<Indexed>>()?);
    refusals
        .push(("a derived space declared plain", refused_before_validation::<Solo<PlainOtherIndex>>(&store, config(&store))?));

    let store = notes(&["", "a"])?;
    refusals.push(("a move it can't make", refused_before_validation::<Solo<OwnNotes>>(&store, config(&store))?));

    let store = seeded_world(20, 3)?;
    let unbacked = DatabaseConfig::new(store.path()).back_up_before_migrations(true);
    refusals.push(("a migration with nowhere to back up", refused_before_validation::<WorldV2>(&store, unbacked)?));
    refusals.push((
        "a staging mistake with a migration pending",
        refused_before_validation::<PendingWithDottedVariant>(&store, config(&store))?,
    ));
    drop(store.open::<WorldV2>()?);
    refusals.push(("a store further on in its history", refused_before_validation::<WorldV1>(&store, config(&store))?));

    let store = notes(&["a"])?;
    let open = store.open::<Solo<Notes>>()?;
    let calls = std::cell::Cell::new(0);
    let elsewhere = Database::<Solo<Notes>>::open_with(store.config(), || {
        calls.set(calls.get() + 1);
        Ok(())
    });
    assert!(elsewhere.is_err() && calls.get() == 0, "a store open elsewhere is refused before `on_validated`");
    drop(open);

    for (what, refused) in &refusals {
        println!("{what}: {refused}");
    }
    Ok(())
}

#[test]
fn regression_on_validated_never_runs_for_a_move_it_cant_make_with_a_migration_pending() -> Result<()> {
    // The space moved is one no pending migration touches, so its rows are the same before the migration and after, and
    // the move can be refused up front like every other refusal
    let store = seeded_world(20, 3)?;
    store.with::<WorldWithNotes, _>(|db| {
        let mut tx = db.write_tx()?;
        for key in ["", "a"] {
            db.test.strings.insert(&mut tx, key, Slice::from(key.as_bytes()))?;
        }
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    let refused = refused_before_validation::<PendingWithOwnStrings>(&store, store.config())?;
    assert!(refused.contains("`test/strings` holds a row under a key that encodes to nothing"), "{refused}");
    assert!(store.archives()?.is_empty(), "no backup was taken");
    Ok(())
}
