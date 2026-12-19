//! Stores in throwaway folders, and a raw view of what a store holds, read with plain fjall rather than through the code
//! under test.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use easy_rkyv::Rkyv;
use fjall::{KeyspaceCreateOptions, OptimisticTxDatabase, PersistMode};

use super::crash::{CrashBody, Crashed, run_child};
use crate::crash::CrashPoint;
use crate::meta::{LastMigration, MigrationInProgress, PreMigrationBackup, SpaceEntry};
use crate::schema::Schema;
use crate::space::RawSpace;
use crate::{BackupSettings, Database, DatabaseConfig, Dedicated};

/// Every row of a keyspace, as stored
pub type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// A store in a fresh folder of its own under the run's folder, deleted when it's dropped. Its config always backs
/// the store up before migrations run. Open its databases after it, so they close before it goes.
pub struct TempStore {
    root: PathBuf,
    /// Whether the folder outlives this, as a crash child's view of its parent's store does
    borrowed: bool,
}

impl TempStore {
    pub fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = super::run_dir().join(format!("store-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        if root.exists() {
            std::fs::remove_dir_all(&root)?;
        }
        std::fs::create_dir_all(&root).with_context(|| format!("Making {}", root.display()))?;
        Ok(Self {
            root,
            borrowed: false,
        })
    }

    /// The store another process made at `root`, which this leaves in place
    pub(crate) fn borrowed(root: PathBuf) -> Self {
        Self {
            root,
            borrowed: true,
        }
    }

    /// The folder holding the store and its backups
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The store's own folder
    pub fn path(&self) -> PathBuf {
        self.root.join("store")
    }

    /// Where its backups go, pre-migration ones included
    pub fn backups(&self) -> PathBuf {
        self.root.join("backups")
    }

    /// Backups into [`backups`](Self::backups), with scheduled ones off
    pub fn backup_settings(&self) -> BackupSettings {
        let settings = BackupSettings::new(self.backups(), 4, 0);
        settings.set_enabled(false);
        settings
    }

    pub fn config(&self) -> DatabaseConfig {
        DatabaseConfig::new(self.path()).backup(&self.backup_settings()).back_up_before_migrations(true)
    }

    /// Opens the store as the schema `S`, whatever it was opened as before
    pub fn open<S: Schema>(&self) -> Result<Database<S>> {
        Database::open(self.config())
    }

    /// Opens the store with `stage` staging its spaces, through `init.group(…)` and `stage` on the group, and no
    /// migrations, for spaces a suite only decides on as it runs
    pub fn open_staged<T>(&self, stage: impl Fn(&mut crate::database::DatabaseInitializer) -> Result<T>) -> Result<Database<T>> {
        Database::open_staged(self.config(), stage, || Ok(()))
    }

    /// Opens the store as the schema `S`, runs `work` on it, and closes it again, so whatever comes next finds it
    /// closed, as the raw view and a crash child need it
    pub fn with<S: Schema, T>(&self, work: impl FnOnce(&Database<S>) -> Result<T>) -> Result<T> {
        work(&self.open::<S>()?)
    }

    /// The store as plain fjall opens it, which it has to be closed for
    pub fn raw(&self) -> Result<Raw> {
        Raw::open(&self.path())
    }

    /// Every problem [`audit`](super::audit) finds in the closed store, and anything a backup left half done in its
    /// backup folder: a staged pre-migration backup, a copy of the whole store, or an archive still being copied in
    pub fn audit(&self) -> Result<Vec<String>> {
        let mut problems = self.raw()?.audit()?;
        for name in self.archives()? {
            if name == "pre-migration.staging" || name.ends_with(".incoming") {
                problems.push(format!("the backup folder still holds `{name}`, left by a backup that didn't finish"));
            }
        }
        Ok(problems)
    }

    /// Every keyspace of the closed store with every row it holds, to compare a store before and after something that
    /// should have written nothing
    pub fn dump(&self) -> Result<BTreeMap<String, Rows>> {
        match self.path().exists() {
            true => self.raw()?.dump(),
            false => Ok(BTreeMap::new()),
        }
    }

    /// Every file under the store's root, its backups included, by its path there with its bytes, and every folder,
    /// ending in a `/` with no bytes, so an empty one made shows too. The store's lock file is listed with no bytes,
    /// since an open holds it locked, so this can be taken while the store is open.
    pub fn files(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut files = BTreeMap::new();
        let mut folders = vec![self.root.clone()];
        let lock = self.path().join("lock");
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).with_context(|| format!("Listing {}", folder.display()))? {
                let path = entry?.path();
                let name = path.strip_prefix(&self.root)?.to_string_lossy().replace('\\', "/");
                if path.is_dir() {
                    files.insert(format!("{name}/"), Vec::new());
                    folders.push(path);
                    continue;
                }
                if path == lock {
                    files.insert(name, Vec::new());
                    continue;
                }
                files.insert(name, std::fs::read(&path).with_context(|| format!("Reading {}", path.display()))?);
            }
        }
        Ok(files)
    }

    /// Opens the store as the schema `S`, which has to fail, and checks the open left every row of every keyspace of the
    /// store and every file of its backups as it was. Returns the error with its causes.
    pub fn refusal<S: Schema>(&self) -> Result<String> {
        self.refused(|| self.open::<S>().map(drop))
    }

    /// [`refusal`](Self::refusal) of whatever `open` does, which has to fail
    pub fn refused(&self, open: impl FnOnce() -> Result<()>) -> Result<String> {
        let before = self.contents()?;
        let Err(error) = open() else {
            bail!("The store opened");
        };
        let after = self.contents()?;
        let changed: Vec<&String> = before
            .keys()
            .chain(after.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|name| before.get(*name) != after.get(*name))
            .collect();
        if !changed.is_empty() {
            bail!("The refused open (`{error:#}`) changed {changed:?}");
        }
        Ok(format!("{error:#}"))
    }

    /// What an open that's refused has to leave as it was: every keyspace of the closed store with every row it holds,
    /// as `keyspace {name}`, and every file outside the store's own folder, its backups', byte for byte. fjall rewrites
    /// its own files on any open, as it flushes what it replayed from its journal and compacts, so the store's files are
    /// compared by what they hold.
    fn contents(&self) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut contents: BTreeMap<String, Vec<u8>> =
            self.files()?.into_iter().filter(|(name, _)| !name.starts_with("store/")).collect();
        for (keyspace, rows) in self.dump()? {
            contents.insert(format!("keyspace {keyspace}"), format!("{rows:?}").into_bytes());
        }
        Ok(contents)
    }

    /// A plain fjall database at the store's path, which has to hold nothing yet, to fill with keyspaces kerros never
    /// wrote. Close it before opening the store.
    pub fn plain(&self) -> Result<Raw> {
        if self.path().exists() {
            bail!("There's a store at {} already", self.path().display());
        }
        Ok(Raw {
            database: OptimisticTxDatabase::builder(self.path()).open()?,
        })
    }

    /// The names of the archives in the backup folder, oldest first by name
    pub fn archives(&self) -> Result<Vec<String>> {
        let mut names: Vec<String> = match std::fs::read_dir(self.backups()) {
            Ok(entries) => entries.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect::<Result<_>>()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        names.sort();
        Ok(names)
    }

    /// A copy of this closed store and its backups, in a fresh folder of its own
    pub fn copy(&self) -> Result<TempStore> {
        let copy = TempStore::new()?;
        copy_folder(&self.root, &copy.root)?;
        Ok(copy)
    }

    /// A fresh store holding what the archive `name` in the backup folder holds, as restoring it would leave it, with
    /// this store's archives beside it
    pub fn restored(&self, name: &str) -> Result<TempStore> {
        let restored = TempStore::new()?;
        copy_folder(&self.backups(), &restored.backups())?;
        let archive = std::fs::File::open(self.backups().join(name)).with_context(|| format!("Opening the archive `{name}`"))?;
        tar::Archive::new(zstd::stream::read::Decoder::new(archive)?).unpack(restored.path())?;
        Ok(restored)
    }

    /// Runs `body` on this store in a child process that dies at the `hit`th time it reaches `point`, as a real crash
    /// would, and waits for it. The store must be closed. Fails if the child got past that hit, or failed some other way.
    pub fn crash(&self, body: CrashBody, point: CrashPoint, hit: u64) -> Result<Crashed> {
        run_child(self, body, point, hit)
    }
}

/// Copies the folder `from` with everything in it to `to`, which it creates, each file keeping when it was last
/// written, which backup retention goes by
fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from).with_context(|| format!("Listing {}", from.display()))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
            continue;
        }
        std::fs::copy(entry.path(), &target)?;
        let modified = entry.metadata()?.modified()?;
        std::fs::File::options().write(true).open(&target)?.set_modified(modified)?;
    }
    Ok(())
}

impl Drop for TempStore {
    fn drop(&mut self) {
        if !self.borrowed {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// A store's keyspaces as plain fjall reads them, so a check of a store doesn't go through the code it checks. It's
/// also how a test plants what a bug might leave behind.
pub struct Raw {
    database: OptimisticTxDatabase,
}

impl Raw {
    /// The closed store at `path`, which has to exist, as a store opened here would be created
    pub fn open(path: &Path) -> Result<Self> {
        if !path.join("lock").is_file() {
            bail!("There's no store at {}", path.display());
        }
        Ok(Self {
            database: OptimisticTxDatabase::builder(path).open().with_context(|| format!("Opening {}", path.display()))?,
        })
    }

    /// The store `database` has open, read through its own fjall database
    pub fn of<S>(database: &Database<S>) -> Self {
        Self {
            database: database.fjall().clone(),
        }
    }

    /// The store `space` was opened from, read through its own fjall database
    pub(crate) fn of_space(space: &RawSpace) -> Self {
        Self {
            database: space.database.clone(),
        }
    }

    /// Every keyspace's name, sorted
    pub fn keyspaces(&self) -> Vec<String> {
        let mut names: Vec<String> = self.database.list_keyspace_names().iter().map(ToString::to_string).collect();
        names.sort();
        names
    }

    pub fn exists(&self, keyspace: &str) -> bool {
        self.database.keyspace_exists(keyspace)
    }

    /// Whether `keyspace`, which has to exist, keeps large values apart in blob files, as fjall recorded when it was
    /// created, whatever kerros recorded
    pub fn separates_values(&self, keyspace: &str) -> Result<bool> {
        if !self.exists(keyspace) {
            bail!("There's no keyspace `{keyspace}`");
        }
        Ok(self.database.keyspace(keyspace, KeyspaceCreateOptions::default)?.inner().is_kv_separated())
    }

    /// Every row of `keyspace` in key order, none when it doesn't exist
    pub fn rows(&self, keyspace: &str) -> Result<Rows> {
        self.rows_under(keyspace, &[])
    }

    /// Every row of `keyspace` whose key starts with `scope`, in key order and with `scope` taken off, read through
    /// fjall alone
    pub fn rows_under(&self, keyspace: &str, scope: &[u8]) -> Result<Rows> {
        if !self.exists(keyspace) {
            return Ok(Vec::new());
        }
        let keyspace = self.database.keyspace(keyspace, KeyspaceCreateOptions::default)?;
        fjall::Readable::prefix(&self.database.read_tx(), &keyspace, scope)
            .map(|guard| {
                let (key, value) = guard.into_inner()?;
                Ok((key[scope.len()..].to_vec(), value.to_vec()))
            })
            .collect()
    }

    pub fn dump(&self) -> Result<BTreeMap<String, Rows>> {
        self.keyspaces().into_iter().map(|name| Ok((name.clone(), self.rows(&name)?))).collect()
    }

    /// Every record of `meta`, decoded
    pub fn meta(&self) -> Result<MetaRecords> {
        MetaRecords::read(&self.rows("meta")?)
    }

    /// The rows of the space or part `space`, keys without its id, as its `space/` entry locates them
    pub fn space_rows(&self, space: &str) -> Result<Rows> {
        let meta = self.meta()?;
        let entry = meta.spaces.get(space).with_context(|| format!("`{space}` has no `space/` entry"))?;
        let scope = match entry.tree.as_str() {
            "shared" => entry.id.to_be_bytes().to_vec(),
            _ => Vec::new(),
        };
        self.rows_under(&entry.tree, &scope)
    }

    /// Writes `value` under `key` in `keyspace`, creating it if it's missing, and syncs
    pub fn insert(&self, keyspace: &str, key: &[u8], value: &[u8]) -> Result<()> {
        let keyspace = self.database.keyspace(keyspace, KeyspaceCreateOptions::default)?;
        keyspace.inner().insert(key, value)?;
        Ok(self.database.persist(PersistMode::SyncAll)?)
    }

    pub fn delete_keyspace(&self, keyspace: &str) -> Result<()> {
        if !self.exists(keyspace) {
            bail!("There's no keyspace `{keyspace}` to delete");
        }
        let keyspace = self.database.keyspace(keyspace, KeyspaceCreateOptions::default)?;
        Ok(self.database.inner().delete_keyspace(keyspace.inner().clone())?)
    }

    /// Writes `entry` as the `space/` entry of `space`, as an open records a space
    pub fn plant_entry(&self, space: &str, entry: &Entry) -> Result<()> {
        let entry = SpaceEntry {
            id: entry.id,
            tree: entry.tree.clone(),
            hash: entry.hash,
            type_name: entry.type_name.clone(),
            derived_by: entry.derived_by.clone(),
        };
        self.insert("meta", format!("space/{space}").as_bytes(), &Rkyv::serialize(&entry)?)
    }

    /// Creates `keyspace` with nothing in it, and syncs
    pub fn create_keyspace(&self, keyspace: &str) -> Result<()> {
        self.database.keyspace(keyspace, KeyspaceCreateOptions::default)?;
        Ok(self.database.persist(PersistMode::SyncAll)?)
    }

    /// Writes `next` as the id the next new space gets
    pub fn plant_next_space_id(&self, next: u32) -> Result<()> {
        self.insert("meta", b"next_space_id", &next.to_be_bytes())
    }

    /// Writes `sweep_owed`, as a change does that can leave rows in `shared` under an id no space has
    pub fn plant_sweep_owed(&self) -> Result<()> {
        self.insert("meta", b"sweep_owed", &[])
    }

    /// Writes `settings` as the recorded settings of `tree`, as creating it does
    pub fn plant_tree_record(&self, tree: &str, settings: &Dedicated) -> Result<()> {
        self.insert("meta", format!("tree/{tree}").as_bytes(), &Rkyv::serialize(settings)?)
    }

    /// Writes a `migration_in_progress` record, as a migration does once it has reserved its targets
    pub fn plant_migration_in_progress(&self, identity: u128, ids: &[(u16, &str)]) -> Result<()> {
        let record = MigrationInProgress {
            identity,
            ids: ids.iter().map(|(id, tree)| (*id, (*tree).to_owned())).collect(),
        };
        self.insert("meta", b"migration_in_progress", &Rkyv::serialize(&record)?)
    }
}

/// A `space/` entry
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u16,
    pub tree: String,
    pub hash: u128,
    pub type_name: String,
    pub derived_by: Option<String>,
}

/// The store's last migration
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub identity: u128,
    pub name: String,
    pub count: u64,
}

/// Every record of `meta`, each decoded as its key says
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetaRecords {
    /// `meta_format`, as stored
    pub format: Option<Vec<u8>>,
    pub spaces: BTreeMap<String, Entry>,
    /// The settings recorded for each tree
    pub trees: BTreeMap<String, Dedicated>,
    pub next_space_id: Option<u32>,
    /// The derivations owed a rebuild
    pub rebuilds: BTreeSet<String>,
    pub last_migration: Option<Last>,
    /// The identity and the reserved ids of a migration that didn't commit
    pub in_progress: Option<(u128, Vec<(u16, String)>)>,
    /// The archive of the pre-migration backup an open recorded
    pub pre_migration_backup: Option<String>,
    pub sweep_owed: bool,
    /// Keys that are none of the above
    pub unknown: Vec<String>,
}

impl MetaRecords {
    fn read(rows: &Rows) -> Result<Self> {
        let mut records = Self::default();
        for (key, value) in rows {
            let key = String::from_utf8(key.clone()).context("A meta key isn't UTF-8")?;
            if let Some(space) = key.strip_prefix("space/") {
                let entry = Rkyv::deserialize_untrusted::<SpaceEntry>(value)
                    .with_context(|| format!("The entry of `{space}` doesn't read"))?;
                let entry = Entry {
                    id: entry.id,
                    tree: entry.tree,
                    hash: entry.hash,
                    type_name: entry.type_name,
                    derived_by: entry.derived_by,
                };
                records.spaces.insert(space.to_owned(), entry);
            } else if let Some(tree) = key.strip_prefix("tree/") {
                let settings = Rkyv::deserialize_untrusted::<Dedicated>(value)
                    .with_context(|| format!("The settings of the tree `{tree}` don't read"))?;
                records.trees.insert(tree.to_owned(), settings);
            } else if let Some(derivation) = key.strip_prefix("rebuild/") {
                records.rebuilds.insert(derivation.to_owned());
            } else {
                match key.as_str() {
                    "meta_format" => records.format = Some(value.clone()),
                    "next_space_id" => {
                        let next: [u8; 4] = value.as_slice().try_into().context("`next_space_id` isn't 4 bytes")?;
                        records.next_space_id = Some(u32::from_be_bytes(next));
                    }
                    "last_migration" => {
                        let last = Rkyv::deserialize_untrusted::<LastMigration>(value)?;
                        records.last_migration = Some(Last {
                            identity: last.identity,
                            name: last.name,
                            count: last.count,
                        });
                    }
                    "migration_in_progress" => {
                        let in_progress = Rkyv::deserialize_untrusted::<MigrationInProgress>(value)?;
                        records.in_progress = Some((in_progress.identity, in_progress.ids));
                    }
                    "pre_migration_backup" => {
                        let backup = Rkyv::deserialize_untrusted::<PreMigrationBackup>(value)?;
                        records.pre_migration_backup = Some(backup.archive);
                    }
                    "sweep_owed" => records.sweep_owed = true,
                    _ => records.unknown.push(key),
                }
            }
        }
        Ok(records)
    }
}
