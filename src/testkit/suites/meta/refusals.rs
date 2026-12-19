//! Every way an open is refused leaves the store and its backups byte for byte as they were, with migrations pending too
//!
//! A refusal that came after the backup or a migration would leave a store the build before can't open and this one
//! still refuses.

#![allow(dead_code, reason = "most groups are only opened, to be refused")]

use anyhow::{Result, bail};
use kerros::prelude::*;
use kerros::testkit::scenarios::seeded_world;
use kerros::testkit::world::{
    AddEmails, ContactSpacesV1, ContactSpacesV2, OrgSpacesV1, Solo, WorldV1, WorldV1WithRegions, WorldV2, chunks, dedicated,
};
use kerros::testkit::{TempStore, assert_none};
use kerros::{
    Database, DatabaseConfig, HeldBlobOptions, HeldBlobSpace, NoTx, PersistMode, Schema, Slice, SpaceGroup, StoreSpace, Variant,
};

fn held(blobs: Vec<&'static str>) -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: blobs.into_iter().map(Variant::new).collect(),
        chunks: chunks(),
    }
}

type Files = HeldBlobSpace<u32, u32, u32>;

/// Mistakes in how a space is declared, which staging finds
#[derive(SpaceGroup)]
struct DottedVariant {
    #[space(options = held(vec!["a.b"]))]
    files: Files,
}

#[derive(SpaceGroup)]
struct NoVariants {
    #[space(options = held(vec![]))]
    files: Files,
}

#[derive(SpaceGroup)]
struct SameVariants {
    #[space(options = held(vec!["blobs", "blobs"]))]
    files: Files,
}

/// [`WorldV2`], whose `AddEmails` a store of [`WorldV1`] still has to run, with a group of each mistake beside it. A
/// schema with migrations can't be generic, since its history is one fixed set of types.
macro_rules! pending_with {
    ($($schema:ident: $group:ty;)*) => {$(
        #[derive(Schema)]
        #[schema(migrations = [AddEmails])]
        struct $schema {
            contacts: ContactSpacesV2,
            orgs: OrgSpacesV1,
            added: $group,
        }
    )*};
}

pending_with! {
    PendingWithDottedVariant: DottedVariant;
    PendingWithNoVariants: NoVariants;
    PendingWithSameVariants: SameVariants;
}

/// [`WorldV1`] with a group of `G` beside it, so nothing is pending
#[derive(Schema)]
struct CurrentWith<G> {
    contacts: ContactSpacesV1,
    orgs: OrgSpacesV1,
    added: G,
}

/// A store of [`WorldV1`] with a few contacts and notes
fn world() -> Result<TempStore> {
    seeded_world(20, 3)
}

/// Checks that opening a store of [`WorldV1`] as `S` is refused, writing nothing, with an error holding `expected`,
/// and that the store then opens as it was and audits clean
fn refused_untouched<S: Schema>(store: &TempStore, expected: &str) -> Result<()> {
    let refused = store.refusal::<S>()?;
    assert!(refused.contains(expected), "`{}` was refused with `{refused}`", std::any::type_name::<S>());
    assert!(store.archives()?.is_empty(), "no backup was taken");
    store.with::<WorldV1, _>(|db| {
        let _: () = assert_eq!(db.contacts.contacts.len(&NoTx)?, 20);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

const DOTTED_VARIANT: &str = "`a.b` isn't a variant name";
const NO_VARIANTS: &str = "`HeldBlobSpace` needs at least one variant";
const SAME_VARIANTS: &str = "`HeldBlobSpace` variant names must be distinct";

#[test]
fn a_staging_mistake_is_refused_before_anything_is_written_with_nothing_pending() -> Result<()> {
    let store = world()?;
    refused_untouched::<CurrentWith<DottedVariant>>(&store, DOTTED_VARIANT)?;
    refused_untouched::<CurrentWith<NoVariants>>(&store, NO_VARIANTS)?;
    refused_untouched::<CurrentWith<SameVariants>>(&store, SAME_VARIANTS)
}

#[test]
fn regression_a_staging_mistake_is_refused_before_the_backup_and_the_migrations_with_one_pending() -> Result<()> {
    let store = world()?;
    refused_untouched::<PendingWithDottedVariant>(&store, DOTTED_VARIANT)?;
    refused_untouched::<PendingWithNoVariants>(&store, NO_VARIANTS)?;
    refused_untouched::<PendingWithSameVariants>(&store, SAME_VARIANTS)
}

#[test]
fn a_space_stored_and_not_declared_is_refused_before_the_backup_with_a_migration_pending() -> Result<()> {
    let store = world()?;
    drop(store.open::<WorldV1WithRegions>()?);
    let refused = store.refusal::<WorldV2>()?;
    assert!(refused.contains("`regions/regions` is stored but not declared"), "{refused}");
    assert!(store.archives()?.is_empty(), "no backup was taken");
    drop(store.open::<WorldV1WithRegions>()?);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_space_stored_as_another_type_is_refused_before_the_backup_with_a_migration_pending() -> Result<()> {
    let store = world()?;
    let raw = store.raw()?;
    let mut entry = raw.meta()?.spaces["orgs/orgs"].clone();
    entry.hash ^= 1;
    entry.type_name = "RkyvSpace<OrgKeyV1, OrgV0>".into();
    raw.plant_entry("orgs/orgs", &entry)?;
    drop(raw);
    let refused = store.refusal::<WorldV2>()?;
    assert!(refused.contains("`orgs/orgs` is stored as `RkyvSpace<OrgKeyV1, OrgV0>`"), "{refused}");
    assert!(store.archives()?.is_empty(), "no backup was taken");
    Ok(())
}

#[test]
fn a_store_ahead_of_this_build_is_refused_untouched() -> Result<()> {
    let store = world()?;
    drop(store.open::<WorldV2>()?);
    let archives = store.archives()?;
    let refused = store.refusal::<WorldV1>()?;
    assert!(refused.contains("AddEmails"), "the refusal names what this build doesn't know: {refused}");
    assert_eq!(store.archives()?, archives);
    drop(store.open::<WorldV2>()?);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn an_open_vetoed_once_its_checks_pass_writes_nothing() -> Result<()> {
    let veto = || bail!("the new build isn't sound");
    let store = world()?;
    let refused = store.refused(|| Database::<WorldV1>::open_with(store.config(), veto).map(drop))?;
    assert_eq!(refused, "the new build isn't sound");
    let refused = store.refused(|| Database::<WorldV2>::open_with(store.config(), veto).map(drop))?;
    assert_eq!(refused, "the new build isn't sound", "a pending migration isn't backed up for or run");
    drop(store.open::<WorldV2>()?);
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_migration_pending_with_nowhere_to_back_up_is_refused_untouched() -> Result<()> {
    let store = world()?;
    let unbacked = DatabaseConfig::new(store.path()).back_up_before_migrations(true);
    let refused = store.refused(|| Database::<WorldV2>::open(unbacked).map(drop))?;
    assert!(refused.to_lowercase().contains("backup"), "{refused}");
    Ok(())
}

/// An open of a store, by what it is, which is refused
type Refusal = (&'static str, fn(&TempStore) -> Result<()>);

#[test]
fn a_fresh_store_whose_open_is_refused_stays_fresh() -> Result<()> {
    let refusals: [Refusal; 3] = [
        ("vetoed", |store| Database::<WorldV1>::open_with(store.config(), || bail!("vetoed")).map(drop)),
        ("a staging mistake", |store| store.open::<Solo<DottedVariant>>().map(drop)),
        ("a staging mistake beside a good group", |store| store.open::<CurrentWith<DottedVariant>>().map(drop)),
    ];
    for (what, refuse) in refusals {
        let store = TempStore::new()?;
        assert!(refuse(&store).is_err(), "{what}: the open was refused");
        assert_eq!(store.raw()?.keyspaces(), Vec::<String>::new(), "{what}: not even `meta` was made");
        drop(store.open::<WorldV1>()?);
        assert_none(what, &store.audit()?);
    }
    Ok(())
}

#[test]
fn a_store_open_elsewhere_is_refused_and_the_open_one_carries_on() -> Result<()> {
    let store = world()?;
    let db = store.open::<WorldV1>()?;
    let error = format!("{:#}", store.open::<WorldV1>().err().expect("a store can't be opened twice"));
    assert!(error.contains("Locked"), "{error}");
    let mut tx = db.write_tx()?;
    db.orgs.logos.insert(
        &mut tx,
        kerros::testkit::world::OrgKeyV1 {
            id: 1,
        },
        Slice::from(&b"logo"[..]),
    )?;
    tx.commit()??;
    db.persist(PersistMode::SyncAll)?;
    drop(db);
    store.with::<WorldV1, _>(|db| {
        let _: () = assert_eq!(db.orgs.logos.len(&NoTx)?, 1);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

/// Strings in `shared`, one of them empty, then declared in a tree of their own
#[derive(SpaceGroup)]
struct SharedStrings {
    strings: StoreSpace<String, Slice>,
}

#[derive(SpaceGroup)]
struct DedicatedStrings {
    #[space(options = dedicated())]
    strings: StoreSpace<String, Slice>,
}

#[test]
fn regression_a_move_of_a_space_holding_an_empty_key_into_its_own_tree_is_refused_untouched() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<SharedStrings>, _>(|db| {
        let mut tx = db.write_tx()?;
        for key in ["", "a"] {
            db.test.strings.insert(&mut tx, key, Slice::from(key.as_bytes()))?;
        }
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    assert_eq!(
        store.refusal::<Solo<DedicatedStrings>>()?,
        "`test/strings` holds a row under a key that encodes to nothing, like an empty string or `()`, which a tree of \
         its own can't hold. Keep it in `shared`, or remove that row first."
    );
    store.with::<Solo<SharedStrings>, _>(|db| {
        let _: () = assert_eq!(db.test.strings.len(&NoTx)?, 2);
        Ok(())
    })?;

    // With the row gone, it moves
    store.with::<Solo<SharedStrings>, _>(|db| {
        let mut tx = db.write_tx()?;
        db.test.strings.remove(&mut tx, "");
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    store.with::<Solo<DedicatedStrings>, _>(|db| {
        let _: () = assert_eq!(db.test.strings.len(&NoTx)?, 1);
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_meta_record_that_doesnt_read_is_refused_untouched() -> Result<()> {
    let records: [(&[u8], &[u8], &str); 8] = [
        (b"space/contacts/contacts", b"not an entry", "The entry of the space `contacts/contacts` doesn't read"),
        (b"space/contacts/new", &[0; 3], "The entry of the space `contacts/new` doesn't read"),
        (b"tree/space#1", b"not settings", "The recorded settings of the tree `space#1` don't read"),
        (b"next_space_id", &[0, 1, 2], "The next space id isn't 4 bytes"),
        (b"last_migration", b"not a migration", "The store's last migration doesn't read"),
        (b"migration_in_progress", b"x", "The record of the migration in progress doesn't read"),
        (b"pre_migration_backup", b"x", "The record of the pre-migration backup doesn't read"),
        (&[b's', 0xFF, 0xFE], b"", "A meta key isn't UTF-8"),
    ];
    for (key, value, expected) in records {
        let store = world()?;
        store.raw()?.insert("meta", key, value)?;
        let refused = store.refusal::<WorldV1>()?;
        assert!(refused.contains(expected), "{expected}: {refused}");
        assert!(store.archives()?.is_empty());
    }
    Ok(())
}

#[derive(SpaceGroup)]
struct BothVariants {
    #[space(options = held(vec!["blobs", "originals"]))]
    files: Files,
}

#[derive(SpaceGroup)]
struct OneVariant {
    #[space(options = held(vec!["blobs"]))]
    files: Files,
}

#[test]
fn a_variant_taken_out_of_a_plain_held_blob_space_is_refused_untouched() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<BothVariants>, _>(|db| {
        let files = &db.test.files;
        let original = files.stage(Variant::new("originals"), b"original", kerros::ChunkSize::MIN)?;
        let mut tx = kerros::BlobWriteTx::new(db.write_tx()?);
        files.commit_held(&mut tx, 1, &[&original], 2, 3)?;
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    })?;
    let refused = store.refusal::<Solo<OneVariant>>()?;
    assert!(refused.starts_with("`test/files.originals."), "{refused}");
    assert!(refused.contains("like a held blob variant that was taken out"), "{refused}");
    store.with::<Solo<BothVariants>, _>(|db| {
        let files = &db.test.files;
        let _: () = assert_eq!(files.size_of(&NoTx, 1, Variant::new("originals"))?, Some(8));
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}
