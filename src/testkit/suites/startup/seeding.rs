//! The migrations guide's seeding recipe, end to end: a fresh store seeded once, a crash before the seed's commit seeding
//! again, a seeded row deleted staying deleted, and a store from before the flag getting it from the migration and never
//! seeded

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::{CrashPoint, TempStore, die_creating_a_store};
use kerros::{Add, Build, Database, Flag, Migration, NoTx, OptimisticWriteTx, RkyvSpace, Schema, SpaceGroup};

/// The roles a fresh store gets
const ROLES: [(u32, &str); 2] = [(1, "Admin"), (2, "Staff")];

#[derive(Migration)]
#[migration(group = app)]
pub struct AddSeeded {
    seeded: Add<Flag>,
}

impl Migration for AddSeeded {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            seeded: Build::one(()),
        }
    }
}

#[derive(SpaceGroup)]
pub struct AppSpaces {
    pub seeded: Flag,
    pub roles: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [AddSeeded])]
pub struct Seeded {
    pub app: AppSpaces,
}

/// The app before it seeded anything
#[derive(SpaceGroup)]
pub struct AppSpacesBefore {
    pub roles: RkyvSpace<u32, String>,
}

#[derive(Schema)]
pub struct Unseeded {
    pub app: AppSpacesBefore,
}

fn seed(database: &Database<Seeded>, tx: &mut OptimisticWriteTx) -> Result<()> {
    for (id, name) in ROLES {
        database.app.roles.insert(tx, id, name.to_owned())?;
    }
    database.app.seeded.set(tx)
}

/// The recipe's startup block, returning whether it seeded
fn prepare(database: &Database<Seeded>) -> Result<bool> {
    let mut tx = database.write_tx()?;
    let seeding = !database.app.seeded.is_set(&tx)?;
    if seeding {
        seed(database, &mut tx)?;
    }
    tx.commit()??;
    Ok(seeding)
}

fn roles(database: &Database<Seeded>) -> Result<Vec<(u32, String)>> {
    database
        .app
        .roles
        .iter(&NoTx)
        .map(|row| {
            let (id, name) = row?;
            Ok((id.get(), name.as_str().to_owned()))
        })
        .collect()
}

fn seeded_roles() -> Vec<(u32, String)> {
    ROLES.iter().map(|(id, name)| (*id, (*name).to_owned())).collect()
}

#[test]
fn a_fresh_store_is_seeded_once_and_a_role_deleted_since_stays_deleted() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Seeded, _>(|database| {
        assert!(prepare(database)?, "a fresh store skips the migration, which leaves it unseeded");
        assert!(!prepare(database)?);
        assert_eq!(roles(database)?, seeded_roles());
        let mut tx = database.write_tx()?;
        database.app.roles.remove(&mut tx, 2);
        tx.commit()??;
        Ok(())
    })?;
    store.with::<Seeded, _>(|database| {
        assert!(!prepare(database)?, "a reopened store isn't seeded again");
        assert_eq!(roles(database)?, seeded_roles()[..1]);
        Ok(())
    })
}

/// Seeds the store, then dies before the commit
fn seeding_then_dying(store: &TempStore) -> Result<()> {
    let database = store.open::<Seeded>()?;
    let mut tx = database.write_tx()?;
    seed(&database, &mut tx)?;
    die_creating_a_store()
}

#[test]
fn a_crash_before_the_seed_commits_seeds_on_the_next_start() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Seeded>()?);
    store.crash(seeding_then_dying, CrashPoint::Created, 1)?;
    store.with::<Seeded, _>(|database| {
        assert!(roles(database)?.is_empty() && !database.app.seeded.is_set(&NoTx)?, "nothing of the seed committed");
        assert!(prepare(database)?);
        assert_eq!(roles(database)?, seeded_roles());
        Ok(())
    })
}

#[test]
fn a_store_from_before_seeding_gets_the_flag_from_the_migration_and_is_never_seeded() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Unseeded, _>(|database| {
        let mut tx = database.write_tx()?;
        database.app.roles.insert(&mut tx, 9, "Owner".to_owned())?;
        tx.commit()??;
        Ok(())
    })?;
    store.with::<Seeded, _>(|database| {
        assert!(database.app.seeded.is_set(&NoTx)?, "the migration set the flag");
        assert!(!prepare(database)?);
        assert_eq!(roles(database)?, [(9, "Owner".to_owned())]);
        Ok(())
    })
}
