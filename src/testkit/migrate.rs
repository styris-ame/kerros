//! Typed seeding and reading, and [`run_migration`], which runs one migration through the real engine on rows seeded
//! into its old spaces, with no schema to write for either side of it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::marker::PhantomData;

use anyhow::{Context, Result, bail, ensure};

use super::store::{MetaRecords, Raw, Rows, TempStore};
use crate::database::DatabaseInitializer;
use crate::layout::{Listed, MigrationRunner, runner};
use crate::migration::{BuildKey, BuildSpace, Migration, MigrationDecl};
use crate::placement::Placement;
use crate::schema::Schema;
use crate::space::RawSpace;
use crate::space_type::Declared;
use crate::{Database, IntoStored, OptimisticWriteTx, PersistMode, Slice, ToKeySlice, WriteSpace};

/// How many rows the seeding helpers write per transaction
const ROWS_PER_TX: usize = 10_000;

/// Writes `rows` into `space` of `database`, committing every [`ROWS_PER_TX`] rows, and syncs. Returns how many it wrote.
pub fn seed<D, S, K, V>(database: &Database<D>, space: &S, rows: impl IntoIterator<Item = (K, V)>) -> Result<usize>
where
    S: WriteSpace,
    K: ToKeySlice<S::Key>,
    V: IntoStored<S::Codec>,
{
    seed_with(database, rows, |tx, (key, value)| space.insert(tx, key, value))
}

/// Writes every item of `rows` with `write`, committing every [`ROWS_PER_TX`], and syncs. Returns how many it wrote.
fn seed_with<D, T>(
    database: &Database<D>,
    rows: impl IntoIterator<Item = T>,
    mut write: impl FnMut(&mut OptimisticWriteTx, T) -> Result<()>,
) -> Result<usize> {
    let mut written = 0;
    let mut rows = rows.into_iter().peekable();
    while rows.peek().is_some() {
        let mut tx = database.write_tx()?;
        for row in rows.by_ref().take(ROWS_PER_TX) {
            write(&mut tx, row)?;
            written += 1;
        }
        tx.commit()??;
    }
    database.persist(PersistMode::SyncAll)?;
    Ok(written)
}

/// Every row of `space` in key order, owned and typed as a migration's builder takes them. They're read from its tree
/// with fjall alone, and only decoded as its types, so a test's reference never agrees with the engine through the
/// engine's own reads.
pub fn rows<S: BuildSpace>(space: &S) -> Result<Vec<(S::Key, S::Owned)>> {
    let raw = space.raw();
    decode::<S>(Raw::of_space(raw).rows_under(raw.tree(), raw.scope())?)
}

/// `rows`, keys without their scope, decoded as `S` stores them
fn decode<S: BuildSpace>(rows: Rows) -> Result<Vec<(S::Key, S::Owned)>> {
    rows.into_iter()
        .map(|(key, value)| Ok((S::Key::owned_key(&key)?, S::owned_value(Slice::from(value))?)))
        .collect()
}

impl Raw {
    /// Every row of the space `space`, a full name, typed as `S`, which has to be the type the store records for it
    pub fn typed_rows<S: BuildSpace>(&self, space: &str) -> Result<Vec<(S::Key, S::Owned)>> {
        let meta = self.meta()?;
        let entry = meta
            .spaces
            .get(space)
            .with_context(|| format!("The store has no `{space}`. It has {:?}", meta.spaces.keys().collect::<Vec<_>>()))?;
        ensure!(entry.hash == S::HASH, "`{space}` is stored as `{}`, not as `{}`", entry.type_name, std::any::type_name::<S>());
        decode::<S>(self.space_rows(space)?)
    }

    /// Fails listing every way the rows of the space `space`, typed as `S`, differ from `expected`, which can come in any
    /// order
    pub fn assert_rows<S>(&self, space: &str, expected: impl IntoIterator<Item = (S::Key, S::Owned)>) -> Result<()>
    where
        S: BuildSpace<Key: Ord + Debug, Owned: PartialEq + Debug>,
    {
        let actual = self.typed_rows::<S>(space)?;
        println!("`{space}`: {} rows", actual.len());
        super::assert_none(&format!("`{space}` against its reference"), &mismatches(actual, expected));
        Ok(())
    }
}

/// Every way `actual`, rows as read in stored order, differs from `expected`, rows in any order: a key out of order or
/// twice, a key missing or extra, and a value that differs
pub fn mismatches<K: Ord + Debug, V: PartialEq + Debug>(
    actual: Vec<(K, V)>,
    expected: impl IntoIterator<Item = (K, V)>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for pair in actual.windows(2) {
        if pair[0].0 >= pair[1].0 {
            problems.push(format!("{:?} is read after {:?}", pair[1].0, pair[0].0));
        }
    }
    let mut expected: BTreeMap<K, V> = expected.into_iter().collect();
    for (key, value) in actual {
        match expected.remove(&key) {
            Some(wanted) if wanted == value => {}
            Some(wanted) => problems.push(format!("{key:?} is {value:?}, not {wanted:?}")),
            None => problems.push(format!("{key:?} is there as {value:?}, but shouldn't be")),
        }
    }
    problems.extend(expected.into_iter().map(|(key, value)| format!("{key:?} is missing, which should be {value:?}")));
    problems
}

/// The spaces of a store opened as it records them, by full name, when there's no schema to open it as
pub type Recorded = BTreeMap<String, RawSpace>;

/// A space seeded for a migration to run on: its full name, type and placement, with its rows as stored
type Seed = (String, Declared, Placement, Vec<(Slice, Slice)>);

/// Where a migration's targets are built by their full name, as a schema would place them, or `None` for `shared`
type Placer = fn(&str) -> Option<Placement>;

/// A store of seeded rows that `M` is about to run on. See [`run_migration`].
pub struct MigrationRun<M> {
    store: TempStore,
    seeds: Vec<Seed>,
    placement: Placer,
    migration: PhantomData<fn() -> M>,
}

/// Starts a run of the migration `M` on a fresh store. [`seed`](MigrationRun::seed) its old spaces, then
/// [`run`](MigrationRun::run) it: the store is opened with nothing but the seeded spaces and their rows, then again
/// with `M` as the one listed migration, so it goes through the open's every check and the real engine, and then
/// staging and `finish`, with every space it left staged as recorded.
pub fn run_migration<M: Migration>() -> Result<MigrationRun<M>> {
    Ok(MigrationRun {
        store: TempStore::new()?,
        seeds: Vec::new(),
        placement: |_| None,
        migration: PhantomData,
    })
}

impl<M: Migration> MigrationRun<M> {
    /// Seeds the space `space`, a full name, as the type `S` in `shared`, with `rows`
    pub fn seed<S: BuildSpace>(self, space: &str, rows: impl IntoIterator<Item = (S::Key, S::Owned)>) -> Result<Self> {
        self.seed_placed::<S>(space, Placement::Shared, rows)
    }

    /// Seeds the space `space`, a full name, as the type `S` placed as `placement`, with `rows`
    pub fn seed_placed<S: BuildSpace>(
        mut self,
        space: &str,
        placement: impl Into<Placement>,
        rows: impl IntoIterator<Item = (S::Key, S::Owned)>,
    ) -> Result<Self> {
        ensure!(!self.seeds.iter().any(|(seeded, ..)| seeded == space), "`{space}` is seeded twice");
        let rows =
            rows.into_iter().map(|(key, value)| Ok((key.stored_key()?, S::stored_value(value)?))).collect::<Result<_>>()?;
        self.seeds.push((space.to_owned(), Declared::of::<S>(), placement.into(), rows));
        Ok(self)
    }

    /// Builds each of the migration's targets where `placement` puts its full name, as a schema would, rather than in
    /// `shared`
    pub fn placement(mut self, placement: Placer) -> Self {
        self.placement = placement;
        self
    }

    /// Runs the migration on the seeded store
    pub fn run(self) -> Result<Migrated> {
        let (store, placement) = self.seeded()?;
        let before = store.raw()?.meta()?;
        let database = open::<M>(&store, placement)?;
        Ok(Migrated {
            database,
            store,
            before,
            migration: M::DECLARATION,
        })
    }

    /// Runs the migration on the seeded store, which has to fail, and hands back the error with its causes, and the
    /// store closed as the failed open left it, with every row it held before
    pub fn failure(self) -> Result<Failed> {
        let (store, placement) = self.seeded()?;
        let before = store.dump()?;
        let Err(error) = open::<M>(&store, placement) else {
            bail!("Migration `{}` ran", M::DECLARATION.name);
        };
        Ok(Failed {
            error: format!("{error:#}"),
            before,
            store,
        })
    }

    /// The store with the seeded spaces and their rows, closed, and where the migration places its targets
    fn seeded(self) -> Result<(TempStore, Placer)> {
        let Self {
            store,
            seeds,
            placement,
            ..
        } = self;
        let seeded = Database::open_staged(
            store.config(),
            |init| {
                seeds
                    .iter()
                    .map(|(name, declared, placement, _)| Ok((name.clone(), init.place(name, placement.clone(), declared)?)))
                    .collect::<Result<Recorded>>()
            },
            || Ok(()),
        )
        .context("Opening the store to seed")?;
        for (name, .., rows) in &seeds {
            let space = &seeded[name];
            seed_with(&seeded, rows, |tx, (key, value)| space.insert(tx, key, value.clone()))?;
        }
        drop(seeded);
        Ok((store, placement))
    }
}

/// Opens `store` with `M` as its one listed migration, placing its targets as `placement` says, and stages every space
/// it holds then as recorded
fn open<M: Migration>(store: &TempStore, placement: Placer) -> Result<Database<Recorded>> {
    open_listing(store, &[(M::DECLARATION, runner::<M>())], placement, DatabaseInitializer::stage_recorded)
}

/// Opens `store` listing `migrations`, in order, placing their targets as `placement` says, with `stage` staging its
/// spaces
fn open_listing(
    store: &TempStore,
    migrations: &[(MigrationDecl, MigrationRunner)],
    placement: Placer,
    stage: impl Fn(&mut DatabaseInitializer) -> Result<Recorded>,
) -> Result<Database<Recorded>> {
    let listed = Listed {
        migrations: Box::leak(migrations.iter().map(|(declaration, _)| *declaration).collect()),
        states: &[],
        runners: Box::leak(migrations.iter().map(|(_, runner)| *runner).collect()),
        placement,
        after: None,
    };
    Database::open_listed(store.config(), &listed, stage, || Ok(()))
}

/// A store that migrations run on one after another, as an app's releases would run them: each open lists every
/// migration that ran before, then the new one, so the store is found at the last that ran and only the new one runs.
/// Between them, [`write`](Self::write) writes rows as the app would.
pub struct Timeline {
    store: TempStore,
    ran: Vec<(MigrationDecl, MigrationRunner)>,
    placement: Placer,
}

impl Timeline {
    /// A fresh store with no spaces, which places every space and target where `placement` puts its full name
    pub fn new(placement: Placer) -> Result<Self> {
        let timeline = Self {
            store: TempStore::new()?,
            ran: Vec::new(),
            placement,
        };
        drop(timeline.open()?);
        Ok(timeline)
    }

    /// Opens the store listing every migration that ran, so nothing is pending and whatever a failed one left is thrown
    /// away, with every space it holds staged as recorded
    pub fn open(&self) -> Result<Database<Recorded>> {
        open_listing(&self.store, &self.ran, self.placement, DatabaseInitializer::stage_recorded)
    }

    /// Writes `rows` into the space `space`, a full name, as the type `S`, then removes the rows under `removed`, as
    /// the app would between releases. A space the store doesn't have is created where the placement puts it.
    pub fn write<S: BuildSpace>(
        &self,
        space: &str,
        rows: impl IntoIterator<Item = (S::Key, S::Owned)>,
        removed: impl IntoIterator<Item = S::Key>,
    ) -> Result<()> {
        let declared = Declared::of::<S>();
        let placement = (self.placement)(space).unwrap_or_default();
        let database = open_listing(&self.store, &self.ran, self.placement, |init| {
            let mut spaces = init.stage_recorded()?;
            if !spaces.contains_key(space) {
                spaces.insert(space.to_owned(), init.place(space, placement.clone(), &declared)?);
            }
            Ok(spaces)
        })?;
        write_rows::<S>(&database, space, rows, removed)
    }

    /// Runs `M` on the store, listed after every migration that ran. A failed run is handed back as its error with its
    /// causes, and leaves the store at the migration before, which the next open finds.
    pub fn migrate<M: Migration>(&mut self) -> Result<std::result::Result<(), String>> {
        self.ran.push((M::DECLARATION, runner::<M>()));
        match open_listing(&self.store, &self.ran, self.placement, DatabaseInitializer::stage_recorded) {
            Ok(database) => {
                drop(database);
                Ok(Ok(()))
            }
            Err(error) => {
                self.ran.pop();
                Ok(Err(format!("{error:#}")))
            }
        }
    }

    /// How many migrations ran
    pub fn ran(&self) -> usize {
        self.ran.len()
    }

    pub fn store(&self) -> &TempStore {
        &self.store
    }
}

/// Opens `store` as the schema `S` does, its history placing and checking it, but with every space it holds staged as
/// recorded rather than as `S` declares them, so a test can write to any of them by name. The store has to be one `S`
/// opened already, so nothing is pending and staging has nothing to change.
pub fn recorded_as<S: Schema>(store: &TempStore) -> Result<Database<Recorded>> {
    Database::open_listed(store.config(), &Listed::of::<S>(), DatabaseInitializer::stage_recorded, || Ok(()))
}

/// Writes `rows` into the space `space` of `database`, typed as `S`, and removes the rows under `removed`, in one
/// transaction, and syncs
pub fn write_rows<S: BuildSpace>(
    database: &Database<Recorded>,
    space: &str,
    rows: impl IntoIterator<Item = (S::Key, S::Owned)>,
    removed: impl IntoIterator<Item = S::Key>,
) -> Result<()> {
    let raw = database.get(space).with_context(|| format!("The store has no `{space}`"))?;
    let rows: Vec<(Slice, Slice)> =
        rows.into_iter().map(|(key, value)| Ok((key.stored_key()?, S::stored_value(value)?))).collect::<Result<_>>()?;
    let removed: Vec<Slice> = removed.into_iter().map(|key| key.stored_key()).collect::<Result<_>>()?;
    let mut tx = database.write_tx()?;
    for (key, value) in rows {
        raw.insert(&mut tx, &key, value)?;
    }
    for key in removed {
        raw.remove(&mut tx, &key);
    }
    tx.commit()??;
    database.persist(PersistMode::SyncAll)?;
    Ok(())
}

/// The space `space` of an open store as the type `S`, read through the engine's own reads, or `None` when it has none
pub fn typed_space<S: BuildSpace>(spaces: &Recorded, space: &str) -> Option<S> {
    spaces.get(space).map(|raw| S::frozen(raw.clone()))
}

/// A migration that failed, as [`MigrationRun::failure`] leaves it
pub struct Failed {
    /// The error the open failed with, with its causes
    pub error: String,
    /// Every keyspace of the seeded store with its rows, before the migration's open
    pub before: BTreeMap<String, Rows>,
    pub store: TempStore,
}

impl Failed {
    /// Opens the store again and closes it, with no migration listed, as a later start whose build left the migration
    /// out would. That throws away whatever the failed attempt reserved.
    pub fn reopen(&self) -> Result<()> {
        let database = Database::open_listed(self.store.config(), &Listed::NONE, DatabaseInitializer::stage_recorded, || Ok(()))?;
        drop(database);
        Ok(())
    }

    /// Every row the failed open wrote, changed or deleted, as `keyspace: key`, with a meta key as text and any other
    /// in hex
    pub fn written(&self) -> Result<Vec<String>> {
        let after = self.store.dump()?;
        let keyspaces: BTreeSet<&String> = self.before.keys().chain(after.keys()).collect();
        let mut written = Vec::new();
        for keyspace in keyspaces {
            let rows = |dump: &BTreeMap<String, Rows>| -> BTreeMap<Vec<u8>, Vec<u8>> {
                dump.get(keyspace).into_iter().flatten().cloned().collect()
            };
            let (before, after) = (rows(&self.before), rows(&after));
            let keys: BTreeSet<&Vec<u8>> = before.keys().chain(after.keys()).collect();
            for key in keys.into_iter().filter(|key| before.get(*key) != after.get(*key)) {
                let shown = match keyspace.as_str() {
                    "meta" => String::from_utf8_lossy(key).into_owned(),
                    _ => hex::encode(key),
                };
                written.push(format!("{keyspace}: {shown}"));
            }
        }
        Ok(written)
    }
}

/// A store a migration ran on, open with every space it holds
pub struct Migrated {
    database: Database<Recorded>,
    store: TempStore,
    /// The seeded store's meta, as the migration's open found it
    before: MetaRecords,
    migration: MigrationDecl,
}

impl Migrated {
    /// Every row of the space `space`, a full name, typed as `S`, which has to be the type the store records for it
    pub fn rows<S: BuildSpace>(&self, space: &str) -> Result<Vec<(S::Key, S::Owned)>> {
        self.raw().typed_rows::<S>(space)
    }

    /// Fails listing every way the rows of `space`, typed as `S`, differ from `expected`, which can come in any order
    pub fn assert_rows<S>(&self, space: &str, expected: impl IntoIterator<Item = (S::Key, S::Owned)>) -> Result<()>
    where
        S: BuildSpace<Key: Ord + Debug, Owned: PartialEq + Debug>,
    {
        self.raw().assert_rows::<S>(space, expected)
    }

    /// The full name of every space the store holds
    pub fn spaces(&self) -> Vec<&str> {
        self.database.keys().map(String::as_str).collect()
    }

    pub fn raw(&self) -> Raw {
        Raw::of(&self.database)
    }

    /// The seeded store's meta, as the migration's open found it
    pub fn before(&self) -> &MetaRecords {
        &self.before
    }

    /// The declaration of the migration that ran
    pub fn migration(&self) -> &MigrationDecl {
        &self.migration
    }

    /// Every problem the store audit finds
    pub fn audit(&self) -> Result<Vec<String>> {
        self.raw().audit()
    }

    /// Closes the store and hands back its folder
    pub fn close(self) -> TempStore {
        drop(self.database);
        self.store
    }
}
