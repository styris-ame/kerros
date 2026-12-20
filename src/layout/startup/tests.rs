//! The startup order on real stores: where a store is placed in its build's list and each way that's refused, the
//! checks made before anything is written, fresh stores, the backup taken before migrations, and pruned lists

#![allow(dead_code, reason = "a schema a test only opens a store with is never read")]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use fjall::{Guard, KeyspaceCreateOptions, OptimisticTxDatabase, Slice};
use tempfile::TempDir;

use crate::crash::{CRASH_AT, CrashPoint as Step};
use crate::layout::Layout;
use crate::meta::{LastMigration, META_KEYSPACE, PreMigrationBackup};
use crate::migration::{BuildKey, BuildSpace};
use crate::prelude::*;
use crate::{
    Add, BackupProgress, BackupSettings, Build, Database, DatabaseConfig, Lock, Migration, MigrationDecl, MigrationSpaces, NoTx,
    Read, Readable, Remove, Rename, RkyvSpace, Schema, SpaceGroup,
};

thread_local! {
    /// Whether `LabelsToTags` fails on a row, like code with a bug that's fixed before a later start
    static BROKEN: Cell<bool> = const { Cell::new(false) };
}

#[derive(SpaceGroup)]
pub struct Labelled {
    labels: RkyvSpace<u32, String>,
}

#[derive(SpaceGroup)]
pub struct Tagged {
    tags: RkyvSpace<u32, String>,
}

#[derive(SpaceGroup)]
pub struct Topics {
    topics: RkyvSpace<u32, String>,
}

#[derive(SpaceGroup)]
pub struct Counted {
    topics: RkyvSpace<u32, String>,
    counts: RkyvSpace<u32, u32>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct LabelsToTags {
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
}

impl Migration for LabelsToTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.labels.map(|id, label| match BROKEN.get() && id == 2 {
                true => anyhow::bail!("label {id} is broken"),
                false => Ok(label),
            }),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct TagsToTopics {
    #[migration(to = "topics")]
    tags: Rename<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct CountTopics {
    topics: Read<RkyvSpace<u32, String>>,
    counts: Add<RkyvSpace<u32, u32>>,
}

impl Migration for CountTopics {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            counts: old.topics.map(|_, topic| Ok(u32::try_from(topic.len())?)),
        }
    }
}

/// The store before any migration
#[derive(Schema)]
struct V0 {
    contacts: Labelled,
}

#[derive(Schema)]
#[schema(migrations = [LabelsToTags])]
struct V1 {
    contacts: Tagged,
}

#[derive(Schema)]
#[schema(migrations = [LabelsToTags, TagsToTopics])]
struct V2 {
    contacts: Topics,
}

#[derive(Schema)]
#[schema(migrations = [LabelsToTags, TagsToTopics, CountTopics])]
struct V3 {
    contacts: Counted,
}

/// `CountTopics` as `migrateable lock` would have locked it, after `TagsToTopics`, which only it remembers once the
/// two before it are pruned
pub struct LockedCountTopics;

impl crate::__private::DerivedMigration for LockedCountTopics {}

impl MigrationSpaces for LockedCountTopics {
    const DECLARATION: MigrationDecl = MigrationDecl {
        name: "LockedCountTopics",
        path: concat!(module_path!(), "::LockedCountTopics"),
        lock: Lock::Locked {
            hash: CountTopics::DECLARATION.hash,
            after: Some(TagsToTopics::DECLARATION.identity(Some(LabelsToTags::DECLARATION.identity(None)))),
        },
        ..CountTopics::DECLARATION
    };
    type Old = <CountTopics as MigrationSpaces>::Old;
    type New<'a> = <CountTopics as MigrationSpaces>::New<'a>;
}

impl crate::__private::MigrationTargets for LockedCountTopics {
    fn freeze(spaces: &crate::__private::OldSpaces) -> Self::Old {
        CountTopics::freeze(spaces)
    }

    fn targets<'a>(old: &'a Self::Old, new: Self::New<'a>) -> Vec<crate::__private::Target<'a>> {
        CountTopics::targets(old, new)
    }
}

impl Migration for LockedCountTopics {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        CountTopics::build(old)
    }
}

/// `V3` with `LabelsToTags` and `TagsToTopics` pruned
#[derive(Schema)]
#[schema(migrations = [LockedCountTopics])]
struct Pruned {
    contacts: Counted,
}

/// `V3` with every migration pruned, the newest included
#[derive(Schema)]
struct Unlisted {
    contacts: Counted,
}

mod edited {
    use crate::{Migration, Rename, RkyvSpace};

    /// `TagsToTopics` edited after a dev store ran it
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct TagsToTopics {
        #[migration(to = "subjects")]
        tags: Rename<RkyvSpace<u32, String>>,
    }
}

#[derive(SpaceGroup)]
pub struct Subjects {
    subjects: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [LabelsToTags, edited::TagsToTopics])]
struct V2Edited {
    contacts: Subjects,
}

#[derive(SpaceGroup)]
pub struct LabelledAndTagged {
    labels: RkyvSpace<u32, String>,
    tags: RkyvSpace<u32, String>,
}

/// A dev build that declared `tags` before `LabelsToTags` was written
#[derive(Schema)]
struct TagsByHand {
    contacts: LabelledAndTagged,
}

#[derive(SpaceGroup)]
pub struct TaggedWithTopics {
    tags: RkyvSpace<u32, String>,
    topics: RkyvSpace<u32, String>,
}

/// A dev build that declared `topics` before `TagsToTopics` was written
#[derive(Schema)]
#[schema(migrations = [LabelsToTags])]
struct TopicsByHand {
    contacts: TaggedWithTopics,
}

#[derive(SpaceGroup)]
pub struct LabelledAndMore {
    labels: RkyvSpace<u32, String>,
    more: RkyvSpace<u32, String>,
}

/// A dev build with a space no migration has a word about
#[derive(Schema)]
struct MoreByHand {
    contacts: LabelledAndMore,
}

#[derive(SpaceGroup)]
pub struct NumberedLabels {
    labels: RkyvSpace<u32, u64>,
}

/// A dev build that changed the labels' type with no migration
#[derive(Schema)]
struct NumbersByHand {
    contacts: NumberedLabels,
}

/// Removes the labels without reading them, which a `Discard` says
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropLabels {
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
}

impl Migration for DropLabels {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: Build::empty(),
        }
    }
}

#[derive(Schema)]
#[schema(migrations = [DropLabels])]
struct Misdeclared {
    contacts: Tagged,
}

/// A store, and the directory its backups go to
struct Store {
    dir: TempDir,
    backups: TempDir,
}

impl Store {
    fn new() -> Result<Self> {
        Ok(Self {
            dir: tempfile::tempdir()?,
            backups: tempfile::tempdir()?,
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn config(&self) -> DatabaseConfig {
        DatabaseConfig::new(self.path())
            .backup(&BackupSettings::new(self.backups.path().to_owned(), 4, 0))
            .back_up_before_migrations(true)
    }

    fn open<S: Schema>(&self) -> Result<Database<S>> {
        Database::open(self.config())
    }

    /// The store before any migration, with `count` labels
    fn labelled(count: u32) -> Result<Self> {
        let store = Self::new()?;
        let database = store.open::<V0>()?;
        let mut tx = database.write_tx()?;
        for id in 0..count {
            database.contacts.labels.insert(&mut tx, id, label(id))?;
        }
        tx.commit()??;
        Ok(store)
    }

    /// The error an open as `S` fails with, which has to come before `on_validated` and write nothing
    fn refused<S: Schema>(&self) -> Result<String> {
        self.refused_with::<S>(self.config())
    }

    /// [`refused`](Self::refused), opened with `config`
    fn refused_with<S: Schema>(&self, config: DatabaseConfig) -> Result<String> {
        let before = dump(self.path())?;
        let validated = Cell::new(false);
        let opened = Database::<S>::open_with(config, || {
            validated.set(true);
            Ok(())
        });
        let error = format!("{:#}", opened.err().expect("the open is refused"));
        assert!(!validated.get(), "refused only after `on_validated`: {error}");
        assert!(dump(self.path())? == before, "the refused open wrote: {error}");
        Ok(error)
    }

    /// The error an open as `S` fails with
    fn failure<S: Schema>(&self) -> String {
        format!("{:#}", self.open::<S>().err().expect("the open fails"))
    }

    /// Opens the store as `S`, stopping as if the process died at `step`
    fn crash<S: Schema>(&self, step: Step) {
        CRASH_AT.set(Some(step));
        let error = self.failure::<S>();
        CRASH_AT.set(None);
        assert_eq!(error, format!("Crashed at {step:?}"));
    }

    /// The names of the archives in the backup directory, in order, and nothing else is left there
    fn archives(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(self.backups.path())? {
            let entry = entry?;
            assert!(entry.file_type()?.is_file(), "{:?} is left in the backup directory", entry.file_name());
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    /// What the store's meta says about migrations: its last, the one in progress, and the pre-migration backup
    fn records(&self) -> Result<Records> {
        let config = DatabaseConfig::new(self.path());
        let database = config.open_at(self.path(), false)?;
        let layout = Layout::open(&database, self.path(), config.shared_memtable_size)?;
        let meta = &layout.meta;
        Ok(Records {
            last: meta.last_migration().cloned(),
            reserved: meta.in_progress().map(|in_progress| in_progress.ids.iter().map(|(id, _)| *id).collect()),
            backup: meta.pre_migration_backup().cloned(),
            ids: meta.spaces().map(|(name, entry)| (name.to_owned(), entry.id)).collect(),
        })
    }
}

struct Records {
    last: Option<LastMigration>,
    reserved: Option<Vec<u16>>,
    backup: Option<PreMigrationBackup>,
    ids: BTreeMap<String, u16>,
}

impl Records {
    /// The last migration's name and the count of migrations run
    fn last(&self) -> Option<(&str, u64)> {
        self.last.as_ref().map(|last| (last.name.as_str(), last.count))
    }
}

fn label(id: u32) -> String {
    format!("label {id}")
}

/// Every row of `space`, decoded as a builder takes them
fn rows<S: BuildSpace>(space: &S) -> Result<Vec<(S::Key, S::Owned)>> {
    let raw = space.raw();
    raw.scan(&NoTx, &[])
        .map(|guard| {
            let (key, value) = guard.into_inner()?;
            Ok((S::Key::owned_key(raw.body(&key))?, S::owned_value(value)?))
        })
        .collect()
}

fn labels(count: u32) -> Vec<(u32, String)> {
    (0..count).map(|id| (id, label(id))).collect()
}

/// Every keyspace of the store at `dir`, with every row it holds
fn dump(dir: &Path) -> Result<BTreeMap<String, Vec<(Slice, Slice)>>> {
    let database = OptimisticTxDatabase::builder(dir).open()?;
    let mut dump = BTreeMap::new();
    for name in database.list_keyspace_names() {
        let keyspace = database.keyspace(&name, KeyspaceCreateOptions::default)?;
        let rows = Readable::iter(&NoTx, &database, &keyspace).map(Guard::into_inner).collect::<fjall::Result<_>>()?;
        dump.insert(name.to_string(), rows);
    }
    Ok(dump)
}

/// The identity of the `index`th migration of `S`'s list
fn identity<S: Schema>(index: usize) -> u128 {
    let mut predecessor = None;
    for migration in &S::MIGRATIONS[..=index] {
        predecessor = Some(migration.identity(predecessor));
    }
    predecessor.expect("`S` lists it")
}

#[test]
fn a_fresh_store_starts_at_the_end_of_its_list_and_runs_nothing() -> Result<()> {
    let store = Store::new()?;
    drop(store.open::<V3>()?);
    let records = store.records()?;
    assert_eq!(records.last(), Some(("CountTopics", 0)));
    assert_eq!(records.last.map(|last| last.identity), Some(identity::<V3>(2)));
    assert_eq!(records.ids.keys().collect::<Vec<_>>(), ["contacts/counts", "contacts/topics"]);
    assert_eq!(store.archives()?, Vec::<String>::new(), "nothing was pending, so nothing was backed up");

    let database = store.open::<V3>()?;
    assert!(rows(&database.contacts.topics)?.is_empty());
    Ok(())
}

#[test]
fn a_fresh_store_with_a_pruned_list_starts_where_the_full_list_ends() -> Result<()> {
    let store = Store::new()?;
    drop(store.open::<Pruned>()?);
    let records = store.records()?;
    assert_eq!(records.last(), Some(("LockedCountTopics", 0)));
    assert_eq!(records.last.map(|last| last.identity), Some(identity::<V3>(2)), "a lock never changes an identity");

    // The full list agrees with it, so a build listing every migration opens it with nothing pending
    drop(store.open::<V3>()?);
    assert_eq!(store.records()?.last(), Some(("LockedCountTopics", 0)));
    assert_eq!(store.archives()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_fresh_store_checks_what_every_listed_migration_describes_and_is_left_empty() -> Result<()> {
    let store = Store::new()?;
    let error = store.refused::<Misdeclared>()?;
    assert!(
        error.starts_with("migration `DropLabels` removes `contacts/labels`, but no builder reads its rows"),
        "{error}"
    );
    assert!(dump(store.path())?.is_empty());

    let error = Database::<V3>::open_with(store.config(), || Err(anyhow::anyhow!("not sound"))).err();
    assert_eq!(error.map(|error| error.to_string()).as_deref(), Some("not sound"));
    assert!(dump(store.path())?.is_empty(), "a fresh store is only created once `on_validated` passes");
    Ok(())
}

#[test]
fn a_fresh_store_whose_creation_is_cut_short_is_finished_on_the_next_open() -> Result<()> {
    let store = Store::new()?;
    CRASH_AT.set(Some(Step::Created));
    let opened = store.open::<V3>();
    CRASH_AT.set(None);
    assert_eq!(format!("{:#}", opened.err().expect("the open stops")), "Crashed at Created");
    let records = store.records()?;
    assert_eq!((records.last(), records.ids.len()), (Some(("CountTopics", 0)), 0), "created, with no spaces yet");

    // Not fresh any more, and at the end of the list, so the open only stages the spaces
    drop(store.open::<V3>()?);
    let records = store.records()?;
    assert_eq!((records.last(), records.ids.len()), (Some(("CountTopics", 0)), 2));
    assert_eq!(store.archives()?, Vec::<String>::new());

    // Cut short before its first write, a store holds an empty `meta` and is still fresh
    let store = Store::new()?;
    OptimisticTxDatabase::builder(store.path()).open()?.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?;
    drop(store.open::<Pruned>()?);
    assert_eq!(store.records()?.last(), Some(("LockedCountTopics", 0)));
    Ok(())
}

#[test]
fn a_store_runs_every_migration_after_its_last_and_backs_up_once_before_them() -> Result<()> {
    let store = Store::labelled(3)?;
    let database = store.open::<V3>()?;
    assert_eq!(rows(&database.contacts.topics)?, labels(3));
    assert_eq!(rows(&database.contacts.counts)?, (0..3).map(|id| (id, 7)).collect::<Vec<_>>());
    drop(database);

    let records = store.records()?;
    assert_eq!(records.last(), Some(("CountTopics", 3)));
    assert_eq!(store.archives()?, ["pre-migration-1.tar.zst"]);
    // `labels` lived in `shared`, and removing it owed the sweep that freed its rows
    let in_shared: std::collections::BTreeSet<u16> =
        dump(store.path())?["shared"].iter().map(|(key, _)| u16::from_be_bytes([key[0], key[1]])).collect();
    assert_eq!(in_shared, records.ids.values().copied().collect());
    assert_eq!((records.reserved, records.backup), (None, None), "a successful open forgets the backup");
    Ok(())
}

#[test]
fn a_history_that_disagrees_with_the_list_is_refused_before_anything_is_written() -> Result<()> {
    let pruned_from = |ran: &str| {
        format!(
            "This store's last migration is `{ran}`, which isn't in this build's list, and isn't the one the list's first \
             migration, `LockedCountTopics`, comes after. The store is older than the oldest migration this build has \
             (open it with an older release first), or it ran migrations this build doesn't have (a newer build, \
             another branch, or an unlocked migration edited since it ran)."
        )
    };

    // Too old for a pruned list
    let store = Store::labelled(3)?;
    assert_eq!(
        store.refused::<Pruned>()?,
        "This store has run no migrations, but this build's list starts after migrations it no longer has: its first, \
         `LockedCountTopics`, comes after one that was pruned. The store is older than the oldest migration this build \
         has, so open it with an older release first."
    );
    drop(store.open::<V1>()?);
    assert_eq!(store.refused::<Pruned>()?, pruned_from("LabelsToTags"));

    // Opened by an older build
    drop(store.open::<V3>()?);
    assert_eq!(
        store.refused::<V2>()?,
        "This store's last migration is `CountTopics`, which isn't in this build's list, and isn't the one the list's \
         first migration, `LabelsToTags`, comes after. The store is older than the oldest migration this build has \
         (open it with an older release first), or it ran migrations this build doesn't have (a newer build, another \
         branch, or an unlocked migration edited since it ran)."
    );

    // Every migration pruned, the newest included
    assert_eq!(
        store.refused::<Unlisted>()?,
        "This build lists no migrations, but the store has run `CountTopics`. Prune with `migrateable prune`, which keeps \
         where the list starts in the schema's `after`, or keep at least the newest migration."
    );

    // An unlocked migration edited after it ran
    let store = Store::labelled(3)?;
    drop(store.open::<V2>()?);
    assert_eq!(
        store.refused::<V2Edited>()?,
        "`TagsToTopics`, or an unlocked migration before it (`LabelsToTags`), changed since this store recorded it. \
         They're unlocked, so they may have been edited. Restore the store's pre-migration backup, or delete a dev store \
         created with it already listed, which has none."
    );
    Ok(())
}

#[test]
fn a_pruned_list_runs_on_a_store_that_ran_every_pruned_migration() -> Result<()> {
    let store = Store::labelled(3)?;
    drop(store.open::<V2>()?);
    let database = store.open::<Pruned>()?;
    assert_eq!(rows(&database.contacts.counts)?, (0..3).map(|id| (id, 7)).collect::<Vec<_>>());
    drop(database);
    assert_eq!(store.records()?.last(), Some(("LockedCountTopics", 3)));

    // The store ran what the full list ends with, so that opens it too
    drop(store.open::<V3>()?);
    assert_eq!(store.records()?.last(), Some(("LockedCountTopics", 3)));
    assert_eq!(store.archives()?, ["pre-migration-1.tar.zst", "pre-migration-3.tar.zst"]);

    // An app that never had a migration lists none, and its stores have none
    let store = Store::labelled(3)?;
    drop(store.open::<V0>()?);
    assert_eq!(store.records()?.last(), None);
    Ok(())
}

#[test]
fn an_empty_space_a_pending_migration_adds_or_renames_onto_is_replaced() -> Result<()> {
    let store = Store::new()?;
    {
        let database = store.open::<TagsByHand>()?;
        let mut tx = database.write_tx()?;
        database.contacts.labels.insert(&mut tx, 1, label(1))?;
        tx.commit()??;
    }
    let squatter = store.records()?.ids["contacts/tags"];
    let database = store.open::<V1>()?;
    assert_eq!(rows(&database.contacts.tags)?, [(1, label(1))]);
    drop(database);
    assert_ne!(store.records()?.ids["contacts/tags"], squatter);

    drop(store.open::<TopicsByHand>()?);
    let squatter = store.records()?.ids["contacts/topics"];
    let database = store.open::<V2>()?;
    assert_eq!(rows(&database.contacts.topics)?, [(1, label(1))]);
    drop(database);
    let records = store.records()?;
    assert_ne!(records.ids["contacts/topics"], squatter);
    assert!(!records.ids.contains_key("contacts/tags"));
    Ok(())
}

#[test]
fn a_store_that_disagrees_with_its_place_in_the_history_is_refused_before_anything_is_written() -> Result<()> {
    let squatted = |does: &str, name: &str| {
        format!(
            "migration `{does}`, but the store already has a `{name}` with rows, stored as `RkyvSpace<u32, String>`. \
             Merging the two isn't something to guess at, so empty that space or discard it in a migration before this \
             one."
        )
    };
    let store = Store::new()?;
    {
        let database = store.open::<TagsByHand>()?;
        let mut tx = database.write_tx()?;
        database.contacts.tags.insert(&mut tx, 1, label(1))?;
        tx.commit()??;
    }
    assert_eq!(store.refused::<V1>()?, squatted("LabelsToTags` adds `contacts/tags", "contacts/tags"));

    let store = Store::labelled(1)?;
    drop(store.open::<V1>()?);
    {
        let database = store.open::<TopicsByHand>()?;
        let mut tx = database.write_tx()?;
        database.contacts.topics.insert(&mut tx, 1, label(1))?;
        tx.commit()??;
    }
    assert_eq!(
        store.refused::<V2>()?,
        squatted("TagsToTopics` renames `contacts/tags` to `contacts/topics", "contacts/topics")
    );

    let store = Store::new()?;
    drop(store.open::<MoreByHand>()?);
    assert_eq!(
        store.refused::<V1>()?,
        "`contacts/more` is stored but not declared. Add a migration that removes or discards it, or declare it again."
    );

    let store = Store::new()?;
    drop(store.open::<NumbersByHand>()?);
    assert_eq!(
        store.refused::<V3>()?,
        "`contacts/labels` is stored as `RkyvSpace<u32, u64>` but declared as `RkyvSpace<u32, String>`. Add a migration \
         that changes it."
    );

    // A migration's descriptions are checked before anything is written too, not only on a fresh store
    let store = Store::labelled(1)?;
    let error = store.refused::<Misdeclared>()?;
    assert!(error.starts_with("migration `DropLabels` removes `contacts/labels`"), "{error}");
    Ok(())
}

#[test]
fn a_migration_failing_on_every_start_hands_its_ids_back_each_time_and_backs_up_once() -> Result<()> {
    let store = Store::labelled(5)?;
    BROKEN.set(true);
    let mut reserved = None;
    for attempt in 0..4 {
        if attempt == 2 {
            // The archive went, so the next attempt has to take it again
            std::fs::remove_file(store.backups.path().join("pre-migration-1.tar.zst"))?;
        }
        let error = store.failure::<V1>();
        assert!(error.ends_with("label 2 is broken"), "{error}");
        let records = store.records()?;
        assert_eq!((records.last(), records.ids.len()), (None, 1), "the store is still before the migration");
        let ids = records.reserved.expect("the migration reserved its targets");
        assert_eq!(*reserved.get_or_insert_with(|| ids.clone()), ids, "attempt {attempt} took the ids handed back");
        let backup = records.backup.expect("the backup is recorded");
        assert_eq!((backup.identity, backup.archive.as_str()), (None, "pre-migration-1.tar.zst"));
        assert_eq!(store.archives()?, ["pre-migration-1.tar.zst"], "attempt {attempt}");
    }
    BROKEN.set(false);

    let database = store.open::<V1>()?;
    assert_eq!(rows(&database.contacts.tags)?, labels(5));
    drop(database);
    let records = store.records()?;
    assert_eq!(records.last(), Some(("LabelsToTags", 1)));
    assert_eq!((records.reserved, records.backup), (None, None));
    assert_eq!(Some(vec![records.ids["contacts/tags"]]), reserved, "the fixed migration built under the same id");
    assert_eq!(store.archives()?, ["pre-migration-1.tar.zst"]);
    Ok(())
}

#[test]
fn migrations_run_without_a_backup_unless_the_config_asks_for_one() -> Result<()> {
    let store = Store::labelled(1)?;
    let backups = BackupSettings::new(store.backups.path().to_owned(), 4, 0);
    drop(Database::<V1>::open(DatabaseConfig::new(store.path()).backup(&backups))?);
    let records = store.records()?;
    assert_eq!(records.last(), Some(("LabelsToTags", 1)));
    assert_eq!(records.backup, None);
    assert_eq!(store.archives()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_backup_asked_for_without_a_backup_path_is_refused() -> Result<()> {
    let store = Store::labelled(1)?;
    let unconfigured = || DatabaseConfig::new(store.path()).back_up_before_migrations(true);
    assert_eq!(
        store.refused_with::<V2>(unconfigured())?,
        "2 migrations are pending, and the config asks for a backup before migrations run, but sets no backup path."
    );

    // Refused before the migration left in progress is thrown away, which would be a write
    store.crash::<V1>(Step::Built);
    let error = store.refused_with::<V1>(unconfigured())?;
    assert!(error.starts_with("A migration is pending"), "{error}");
    assert!(store.records()?.reserved.is_some());
    Ok(())
}

#[test]
fn a_crash_at_each_startup_item_is_picked_up_by_the_next_open() -> Result<()> {
    // While throwing away a migration that didn't commit, once its ids are emptied
    let store = Store::labelled(5)?;
    store.crash::<V1>(Step::Built);
    let reserved = store.records()?.reserved.expect("reserved");
    store.crash::<V1>(Step::Emptied);
    assert_eq!(store.records()?.reserved, Some(reserved.clone()), "the record goes last");
    drop(store.open::<V1>()?);
    let records = store.records()?;
    assert_eq!((records.last(), vec![records.ids["contacts/tags"]]), (Some(("LabelsToTags", 1)), reserved));
    assert_eq!(store.archives()?, ["pre-migration-1.tar.zst"], "the attempts took one backup between them");

    // Once the backup has landed and before it's recorded: nothing has run, and the next attempt takes another
    let store = Store::labelled(5)?;
    store.crash::<V1>(Step::BackedUp);
    let records = store.records()?;
    assert_eq!(records.last(), None);
    assert_eq!((records.reserved, records.backup), (None, None));
    drop(store.open::<V1>()?);
    assert_eq!(store.records()?.last(), Some(("LabelsToTags", 1)));
    assert_eq!(store.archives()?, ["pre-migration-1-2.tar.zst", "pre-migration-1.tar.zst"]);

    // Between two migrations: the store is at the first, and backed up again before the rest
    let store = Store::labelled(5)?;
    store.crash::<V3>(Step::MigrationSynced);
    assert_eq!(store.records()?.last(), Some(("LabelsToTags", 1)));
    let database = store.open::<V3>()?;
    assert_eq!(rows(&database.contacts.topics)?, labels(5));
    drop(database);
    assert_eq!(store.records()?.last(), Some(("CountTopics", 3)));
    assert_eq!(store.archives()?, ["pre-migration-1.tar.zst", "pre-migration-2.tar.zst"]);
    Ok(())
}

#[test]
fn a_retry_backs_up_again_when_the_recorded_archive_was_replaced() -> Result<()> {
    let store = Store::labelled(3)?;
    BROKEN.set(true);
    store.failure::<V1>();
    // Another file landed under the archive's name
    std::fs::write(store.backups.path().join("pre-migration-1.tar.zst"), b"not this store")?;
    store.failure::<V1>();
    BROKEN.set(false);
    let backup = store.records()?.backup.expect("recorded");
    assert_eq!(backup.archive, "pre-migration-1-2.tar.zst");
    assert_eq!(store.archives()?, ["pre-migration-1-2.tar.zst", "pre-migration-1.tar.zst"]);
    Ok(())
}

#[test]
fn an_up_to_date_open_of_a_hundred_spaces_writes_nothing_and_reads_no_rows() -> Result<()> {
    use crate::database::StageSpace;
    use crate::{Dedicated, Placement, StoreSpace};

    type Notes = StoreSpace<u32, Slice>;
    let stage = |initializer: &mut crate::database::DatabaseInitializer| -> Result<Vec<Notes>> {
        let mut group = initializer.group("notes");
        (0..100)
            .map(|index| {
                let placement = match index % 10 {
                    0 => Dedicated::new(1024 * 1024).into(),
                    _ => Placement::Shared,
                };
                Notes::stage(&mut group, &format!("notes{index}"), placement)
            })
            .collect()
    };
    let dir = tempfile::tempdir()?;
    {
        let database = Database::open_staged(DatabaseConfig::new(dir.path()), stage, || Ok(()))?;
        let mut tx = database.write_tx()?;
        for space in database.iter() {
            space.insert(&mut tx, 1, Slice::from(&b"note"[..]))?;
        }
        tx.commit()??;
    }
    {
        // Rows under an id no space has, which only a sweep would remove, so they show whether one ran
        let database = OptimisticTxDatabase::builder(dir.path()).open()?;
        let shared = database.keyspace("shared", KeyspaceCreateOptions::default)?;
        shared.inner().insert([3, 232, 0, 0, 0, 1], b"orphan")?;
        database.persist(fjall::PersistMode::SyncAll)?;
    }
    let before = dump(dir.path())?;
    for _ in 0..2 {
        drop(Database::open_staged(DatabaseConfig::new(dir.path()), stage, || Ok(()))?);
        assert!(dump(dir.path())? == before, "the open wrote, or swept `shared`");
    }
    Ok(())
}

/// Writes an empty archive `name` into `dir`, landed `age` ago
fn landed(dir: &Path, name: &str, age: Duration) -> Result<()> {
    let file = std::fs::File::create(dir.join(name))?;
    file.set_modified(SystemTime::now() - age)?;
    Ok(())
}

#[test]
fn pre_migration_archives_are_named_by_the_stores_count_and_only_the_newest_three_are_kept() -> Result<()> {
    let store = Store::labelled(3)?;
    let backups = store.backups.path();
    let hours = |hours: u64| Duration::from_secs(hours * 3600);
    // The store was restored from an older archive, so its count repeats a number an earlier archive has
    landed(backups, "backup_2020-01-01_00-00-00.tar.zst", hours(9))?;
    landed(backups, "pre-migration-1.tar.zst", hours(8))?;
    landed(backups, "pre-migration-7.tar.zst", hours(3))?;
    landed(backups, "pre-migration-8.tar.zst", hours(2))?;

    drop(store.open::<V1>()?);
    assert_eq!(
        store.archives()?,
        [
            "backup_2020-01-01_00-00-00.tar.zst",
            "pre-migration-1-2.tar.zst",
            "pre-migration-7.tar.zst",
            "pre-migration-8.tar.zst"
        ],
        "the oldest went, by when it landed, and the scheduled backup is left to its own retention"
    );

    // A migration that only renames is backed up too
    drop(store.open::<V2>()?);
    assert_eq!(
        store.archives()?,
        [
            "backup_2020-01-01_00-00-00.tar.zst",
            "pre-migration-1-2.tar.zst",
            "pre-migration-2.tar.zst",
            "pre-migration-8.tar.zst"
        ]
    );

    // The archive holds the store as it was before the migrations
    let restored = tempfile::tempdir()?;
    let archive = std::fs::File::open(backups.join("pre-migration-1-2.tar.zst"))?;
    tar::Archive::new(zstd::stream::read::Decoder::new(archive)?).unpack(restored.path())?;
    let database = Database::<V0>::open(DatabaseConfig::new(restored.path()))?;
    assert_eq!(rows(&database.contacts.labels)?, labels(3));
    drop(database);

    // Scheduled backups keep their own retention, which never counts a pre-migration archive
    let settings = BackupSettings::new(backups.to_owned(), 1, 0);
    let database = Database::<V2>::open(DatabaseConfig::new(store.path()).backup(&settings).back_up_before_migrations(true))?;
    let (staging, archive) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let scheduled = database.create_backup(staging.path(), archive.path(), &BackupProgress::default())?;
    let mut expected = vec![scheduled, "pre-migration-1-2.tar.zst".to_owned()];
    expected.extend(["pre-migration-2.tar.zst".to_owned(), "pre-migration-8.tar.zst".to_owned()]);
    assert_eq!(store.archives()?, expected);
    Ok(())
}
