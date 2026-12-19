mod column;
mod composites;
mod crashes;
mod debt;
mod model;
mod rebuilds;
mod renames;

use std::collections::BTreeMap;

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::TempStore;
use kerros::testkit::store::Entry;
use kerros::testkit::world::{AddEmails, ContactKeyV1, ContactV1, ContactV2, contact, dedicated};
use kerros::{Database, PersistMode, RkyvSpace, Schema, Slice, SpaceGroup, StoreSpace};

macro_rules! derivations {
    ($($name:ident = $fingerprint:literal,)*) => {$(
        pub struct $name;

        impl migrateable::Derivation for $name {
            const NAME: &'static str = stringify!($name);
            const FINGERPRINT: u128 = $fingerprint;
        }
    )*};
}

derivations! {
    IndexV1 = 1,
    IndexV2 = 2,
    CacheV1 = 3,
}

pub type Rows32 = StoreSpace<u32, Slice>;

pub fn row(text: &str) -> Slice {
    Slice::from(text.as_bytes())
}

/// Contacts beside indexes rebuilt by two derivations, as a store is before a release that runs `AddEmails`
#[derive(SpaceGroup)]
pub struct Contacts {
    pub contacts: RkyvSpace<ContactKeyV1, ContactV1>,
    #[space(derived_by = IndexV1)]
    pub index: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    pub own_index: Rows32,
    #[space(derived_by = CacheV1)]
    pub cache: Rows32,
}

#[derive(Schema)]
pub struct Released {
    pub contacts: Contacts,
}

/// [`Contacts`] once `AddEmails` has run, its indexes as they were
#[derive(SpaceGroup)]
#[allow(dead_code, reason = "declared to be opened as they were, not read")]
pub struct ContactsWithEmails {
    pub contacts: RkyvSpace<ContactKeyV1, ContactV2>,
    #[space(derived_by = IndexV1)]
    pub index: Rows32,
    #[space(derived_by = IndexV1, options = dedicated())]
    pub own_index: Rows32,
    #[space(derived_by = CacheV1)]
    pub cache: Rows32,
}

/// The release after [`Released`], which runs `AddEmails` and changes no derived space
#[derive(Schema)]
#[schema(migrations = [AddEmails])]
pub struct WithEmails {
    pub contacts: ContactsWithEmails,
}

/// The contacts in every [`Released`] store
pub const CONTACTS: u32 = 20;
/// The rows each of its indexes holds
pub const INDEXED: u32 = 5;

/// A closed [`Released`] store with [`CONTACTS`] contacts and [`INDEXED`] rows in each index, owing no rebuild, or
/// still owing the rebuilds it was created with when `started` is false
pub fn released(started: bool) -> Result<TempStore> {
    let store = TempStore::new()?;
    store.with::<Released, _>(|db| {
        kerros::testkit::migrate::seed(db, &db.contacts.contacts, (0..CONTACTS).map(contact))?;
        let mut tx = db.write_tx()?;
        for number in 0..INDEXED {
            for index in [&db.contacts.index, &db.contacts.own_index, &db.contacts.cache] {
                index.insert(&mut tx, number, row("indexed"))?;
            }
        }
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        if started {
            start_rebuilds(db)?;
        }
        Ok(())
    })?;
    Ok(store)
}

/// Starts every rebuild `db` owes in one transaction, as an app does once it's open, and returns them
pub fn start_rebuilds<S>(db: &Database<S>) -> Result<Vec<String>> {
    let owed = db.pending_rebuilds()?;
    let mut tx = db.write_tx()?;
    for derivation in &owed {
        db.clear_pending_rebuild(&mut tx, derivation);
    }
    tx.commit()??;
    db.persist(PersistMode::SyncAll)?;
    Ok(owed)
}

/// How many rows `shared` holds under `id`
pub fn rows_under(store: &TempStore, id: u16) -> Result<usize> {
    Ok(store.raw()?.rows_under("shared", &id.to_be_bytes())?.len())
}

/// The `space/` entries of `space` and its parts, by full name
pub fn parts(store: &TempStore, space: &str) -> Result<BTreeMap<String, Entry>> {
    let prefix = format!("{space}.");
    Ok(store
        .raw()?
        .meta()?
        .spaces
        .into_iter()
        .filter(|(name, _)| *name == space || name.starts_with(&prefix))
        .collect())
}

/// Every row the part `entry` locates, read raw
pub fn rows_at(store: &TempStore, entry: &Entry) -> Result<usize> {
    let raw = store.raw()?;
    Ok(match entry.tree.as_str() {
        "shared" => raw.rows_under("shared", &entry.id.to_be_bytes())?.len(),
        tree => raw.rows(tree)?.len(),
    })
}

/// The derivations owed a rebuild, as the raw `meta` records them
pub fn owed(store: &TempStore) -> Result<Vec<String>> {
    Ok(store.raw()?.meta()?.rebuilds.into_iter().collect())
}
