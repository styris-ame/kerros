//! The meta keyspace, `meta`, which says where everything is:
//!
//! - `meta_format` → the format the store is in, `1`, which a fresh store writes before anything else
//! - `space/{full name}` → the space's [`SpaceEntry`]: its id, the tree it lives in, and the type it's stored as
//! - `tree/{name}` → the [`Dedicated`] settings the tree was created with, the shared tree's included
//! - `next_space_id` → the id the next new space gets
//! - `rebuild/{derivation}` → nothing, a rebuild the derivation owes a derived space that was emptied or created, until
//!   the app clears it as it starts the rebuild, or the last space naming the derivation goes
//! - `last_migration` → the [`LastMigration`] the store ran, whose identity covers its whole history
//! - `migration_in_progress` → the [`MigrationInProgress`] whose targets are being built, until it commits
//! - `pre_migration_backup` → the [`PreMigrationBackup`] taken before the pending migrations ran, until an open
//!   succeeds
//! - `sweep_owed` → nothing, written with any change that can leave rows in `shared` under an id no space there has,
//!   until `finish` has swept them, so an open that changed nothing reads no rows
//!
//! A space's `space/` entry is the only thing that names its tree, so writing it is what commits a new space or a
//! move. In `shared` every key starts with its space's id, and ids are never reused, so rows a dropped space left behind
//! can never be read as another's. A dedicated tree holds one space, so its keys have no id.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use easy_rkyv::Rkyv;
use fjall::{KeyspaceCreateOptions, OptimisticTxDatabase, OptimisticTxKeyspace, PersistMode};

use crate::batch::{BatchWriter, MIGRATION_BATCH_BYTES};
use crate::placement::Dedicated;
use crate::space_type::Declared;
use crate::{NoTx, Readable};

pub(crate) const META_KEYSPACE: &str = "meta";

/// The tree every shared space lives in
pub(crate) const SHARED_TREE: &str = "shared";

const META_FORMAT: &str = "meta_format";
const SPACE: &str = "space/";
const TREE: &str = "tree/";
const NEXT_SPACE_ID: &str = "next_space_id";
const REBUILD: &str = "rebuild/";
const LAST_MIGRATION: &str = "last_migration";
const MIGRATION_IN_PROGRESS: &str = "migration_in_progress";
const PRE_MIGRATION_BACKUP: &str = "pre_migration_backup";
const SWEEP_OWED: &str = "sweep_owed";

/// The key of the rebuild `derivation` owes
pub(crate) fn rebuild_key(derivation: &str) -> String {
    format!("{REBUILD}{derivation}")
}

/// The derivation of every rebuild owed, read through `tx` from `meta`
pub(crate) fn pending_rebuilds(
    tx: &impl Readable,
    database: &OptimisticTxDatabase,
    meta: &OptimisticTxKeyspace,
) -> fjall::Result<Vec<String>> {
    tx.prefix(database, meta, REBUILD)
        .map(|guard| Ok(String::from_utf8_lossy(&guard.key()?[REBUILD.len()..]).into_owned()))
        .collect()
}

/// The format this build reads and writes, which `meta_format` records
const FORMAT: u32 = 1;

/// The tree the space `id` gets when it's dedicated. It's named by the id, so a rename never touches it.
pub(crate) fn dedicated_tree(id: u16) -> String {
    format!("space#{id}")
}

/// Whether `name` is a tree [`dedicated_tree`] names, exactly as it names it, so `space#01` or `space#+1` is someone
/// else's keyspace
pub(crate) fn is_dedicated_tree(name: &str) -> bool {
    name.strip_prefix("space#").and_then(|id| id.parse::<u16>().ok()).is_some_and(|id| dedicated_tree(id) == name)
}

/// Where a space's rows live: the tree, and the space's id
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Location {
    pub(crate) tree: String,
    pub(crate) id: u16,
}

impl Location {
    pub(crate) fn prefix(&self) -> [u8; 2] {
        self.id.to_be_bytes()
    }

    /// What every key of the space starts with in its tree: its id in `shared`, and nothing in a tree of its own
    pub(crate) fn scope(&self) -> Vec<u8> {
        match self.tree == SHARED_TREE {
            true => self.prefix().to_vec(),
            false => Vec::new(),
        }
    }
}

/// A space's `space/` entry: where its rows live and the type they're stored as. Each part of a composite space has
/// one of its own, with the space's type.
#[derive(Clone, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub(crate) struct SpaceEntry {
    pub(crate) id: u16,
    pub(crate) tree: String,
    /// The space type's [`SpaceType::HASH`](crate::SpaceType::HASH)
    pub(crate) hash: u128,
    /// The space type's name when it was recorded, only for messages
    pub(crate) type_name: String,
    /// The name of the derivation that rebuilds a derived space, and `None` for any other
    pub(crate) derived_by: Option<String>,
}

impl SpaceEntry {
    pub(crate) fn new(location: Location, declared: &Declared) -> Self {
        Self {
            id: location.id,
            tree: location.tree,
            hash: declared.hash,
            type_name: declared.type_name.clone(),
            derived_by: declared.derived_by.clone(),
        }
    }

    pub(crate) fn location(&self) -> Location {
        Location {
            tree: self.tree.clone(),
            id: self.id,
        }
    }
}

/// The last migration a store ran. Its identity covers every migration before it, so it's all the history a store keeps.
#[derive(Clone, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub(crate) struct LastMigration {
    pub(crate) identity: u128,
    /// The struct's name when it ran, only for messages. Empty for a store created under a list pruned to nothing,
    /// which starts at the schema's `after` without knowing its name.
    pub(crate) name: String,
    /// When it committed, in milliseconds since the Unix epoch
    pub(crate) applied_at: i64,
    /// How many migrations the store has run in all, for messages and backup names
    pub(crate) count: u64,
}

impl LastMigration {
    /// How messages name it: by its name in backticks, or as a pruned migration when it has none
    pub(crate) fn described(&self) -> String {
        if self.name.is_empty() {
            "a pruned migration".to_owned()
        } else {
            format!("`{}`", self.name)
        }
    }
}

/// A migration that reserved its targets and hasn't committed: the ids it builds them under, each with its tree. The
/// next open throws them away and hands the ids back, and the migration reruns.
#[derive(Clone, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub(crate) struct MigrationInProgress {
    pub(crate) identity: u128,
    pub(crate) ids: Vec<(u16, String)>,
}

/// The archive an open backed the store up into before its pending migrations, which a retry of a failed open doesn't
/// take again while the store is still where it was then
#[derive(Clone, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub(crate) struct PreMigrationBackup {
    /// The identity of the store's last migration when it was taken, or `None` when it had run none
    pub(crate) identity: Option<u128>,
    /// The archive's name in the backup directory
    pub(crate) archive: String,
    /// Its size, so another file landed under its name later isn't taken for it
    pub(crate) bytes: u64,
}

/// Every entry, as read when the database opens and kept up to date with each change. A change is made here at once
/// and only batched on disk, so a batch that then fails to commit has to fail the open.
#[derive(Clone)]
pub(crate) struct Meta {
    /// `None` only for a fresh store with no `meta` yet, until [`create`](Self::create) creates it
    keyspace: Option<OptimisticTxKeyspace>,
    /// Whether the store is fresh, so `create` still has to write its format
    fresh: bool,
    spaces: BTreeMap<String, SpaceEntry>,
    trees: BTreeMap<String, Dedicated>,
    /// The derivation of every rebuild owed
    rebuilds: BTreeSet<String>,
    next_id: u32,
    last_migration: Option<LastMigration>,
    in_progress: Option<MigrationInProgress>,
    pre_migration_backup: Option<PreMigrationBackup>,
    sweep_owed: bool,
}

impl Meta {
    /// Reads the meta keyspace of the store at `path`, refusing anything that isn't a store in this format rather than
    /// misreading it. It writes nothing, a fresh store's included, which [`create`](Self::create) writes.
    pub(crate) fn open(database: &OptimisticTxDatabase, path: &Path) -> Result<Self> {
        let keyspaces = database.list_keyspace_names();
        if keyspaces.is_empty() {
            return Ok(Self::empty(None));
        }
        let not_a_store = || format!("This folder holds data, but it isn't a kerros store: {}", path.display());
        if !database.keyspace_exists(META_KEYSPACE) {
            bail!(not_a_store());
        }
        // It exists, so this creates nothing
        let keyspace = database.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?;
        match Readable::get(&NoTx, &keyspace, META_FORMAT)? {
            Some(format) => check_format(&format)?,
            // Creating `meta` isn't part of its first write, so a creation cut short between the two leaves it empty
            None if keyspaces.len() == 1 && Readable::iter(&NoTx, database, &keyspace).next().is_none() => {
                return Ok(Self::empty(Some(keyspace)));
            }
            None => bail!(not_a_store()),
        }
        Self::read(database, keyspace)
    }

    /// Reads the meta keyspace of a store that's open already
    pub(crate) fn load(database: &OptimisticTxDatabase) -> Result<Self> {
        Self::read(database, database.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?)
    }

    /// A fresh store's, with nothing recorded
    fn empty(keyspace: Option<OptimisticTxKeyspace>) -> Self {
        Self {
            keyspace,
            fresh: true,
            spaces: BTreeMap::new(),
            trees: BTreeMap::new(),
            rebuilds: BTreeSet::new(),
            next_id: 0,
            last_migration: None,
            in_progress: None,
            pre_migration_backup: None,
            sweep_owed: false,
        }
    }

    /// Whether the store is fresh, with nothing but an empty `meta` if that
    pub(crate) fn is_fresh(&self) -> bool {
        self.fresh
    }

    /// Creates a fresh store: `meta` holding the store's format, and `last`, the last migration listed when it's
    /// created, in one synced write before anything else. It does nothing for a store that exists.
    pub(crate) fn create(&mut self, database: &OptimisticTxDatabase, last: Option<LastMigration>) -> Result<()> {
        if !self.fresh {
            return Ok(());
        }
        let keyspace = match self.keyspace.take() {
            Some(keyspace) => keyspace,
            None => database.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?,
        };
        let mut writer = BatchWriter::new(database, MIGRATION_BATCH_BYTES);
        writer.insert(&keyspace, META_FORMAT, FORMAT.to_be_bytes());
        if let Some(last) = &last {
            writer.insert(&keyspace, LAST_MIGRATION, Rkyv::serialize(last)?);
        }
        writer.commit()?;
        crate::crash::reached(crate::crash::CrashPoint::Creating)?;
        database.persist(PersistMode::SyncAll)?;
        self.keyspace = Some(keyspace);
        self.fresh = false;
        self.last_migration = last;
        Ok(())
    }

    pub(crate) fn keyspace(&self) -> &OptimisticTxKeyspace {
        self.keyspace.as_ref().expect("a fresh store is created before anything is written to its meta")
    }

    fn read(database: &OptimisticTxDatabase, keyspace: OptimisticTxKeyspace) -> Result<Self> {
        let mut meta = Self {
            fresh: false,
            ..Self::empty(Some(keyspace))
        };
        for guard in database.read_tx().iter(database, meta.keyspace()) {
            let (key, value) = guard.into_inner()?;
            let key = std::str::from_utf8(&key).context("A meta key isn't UTF-8")?;
            if let Some(space) = key.strip_prefix(SPACE) {
                let entry = Rkyv::deserialize_untrusted::<SpaceEntry>(&value)
                    .with_context(|| format!("The entry of the space `{space}` doesn't read"))?;
                meta.spaces.insert(space.to_owned(), entry);
            } else if let Some(tree) = key.strip_prefix(TREE) {
                meta.trees.insert(tree.to_owned(), decode_settings(tree, &value)?);
            } else if let Some(derivation) = key.strip_prefix(REBUILD) {
                meta.rebuilds.insert(derivation.to_owned());
            } else if key == NEXT_SPACE_ID {
                let next: [u8; 4] = value.as_ref().try_into().context("The next space id isn't 4 bytes")?;
                meta.next_id = meta.next_id.max(u32::from_be_bytes(next));
            } else if key == LAST_MIGRATION {
                let last = Rkyv::deserialize_untrusted(&value).context("The store's last migration doesn't read")?;
                meta.last_migration = Some(last);
            } else if key == MIGRATION_IN_PROGRESS {
                let in_progress =
                    Rkyv::deserialize_untrusted(&value).context("The record of the migration in progress doesn't read")?;
                meta.in_progress = Some(in_progress);
            } else if key == PRE_MIGRATION_BACKUP {
                let backup =
                    Rkyv::deserialize_untrusted(&value).context("The record of the pre-migration backup doesn't read")?;
                meta.pre_migration_backup = Some(backup);
            } else if key == SWEEP_OWED {
                meta.sweep_owed = true;
            }
        }
        // The counter is written with every entry it hands an id to, but an id an entry holds is never handed out
        // again whatever the counter says
        let past_entries = meta.spaces.values().map(|entry| u32::from(entry.id) + 1).max().unwrap_or(0);
        meta.next_id = meta.next_id.max(past_entries);
        Ok(meta)
    }

    pub(crate) fn entry(&self, space: &str) -> Option<&SpaceEntry> {
        self.spaces.get(space)
    }

    pub(crate) fn spaces(&self) -> impl Iterator<Item = (&str, &SpaceEntry)> {
        self.spaces.iter().map(|(space, entry)| (space.as_str(), entry))
    }

    /// The id of every space in `tree`
    pub(crate) fn ids_in(&self, tree: &str) -> BTreeSet<u16> {
        self.spaces.values().filter(|entry| entry.tree == tree).map(|entry| entry.id).collect()
    }

    /// The settings `tree` was created with
    pub(crate) fn settings(&self, tree: &str) -> Option<&Dedicated> {
        self.trees.get(tree)
    }

    pub(crate) fn trees(&self) -> impl Iterator<Item = (&str, &Dedicated)> {
        self.trees.iter().map(|(tree, settings)| (tree.as_str(), settings))
    }

    /// Takes the next space id. Nothing is written: [`record_next_id`](Self::record_next_id) records the ids taken.
    pub(crate) fn new_id(&mut self) -> Result<u16> {
        let Ok(id) = u16::try_from(self.next_id) else {
            bail!("Every one of the 65,536 space ids has been used, so no new space can be added");
        };
        self.next_id += 1;
        Ok(id)
    }

    /// Records every id taken so far, so none is handed out again once `writer` commits
    pub(crate) fn record_next_id(&self, writer: &mut BatchWriter) {
        writer.insert(self.keyspace(), NEXT_SPACE_ID, self.next_id.to_be_bytes());
    }

    pub(crate) fn last_migration(&self) -> Option<&LastMigration> {
        self.last_migration.as_ref()
    }

    pub(crate) fn in_progress(&self) -> Option<&MigrationInProgress> {
        self.in_progress.as_ref()
    }

    /// Records the migration whose targets are about to be built under the ids `in_progress` lists
    pub(crate) fn begin_migration(&mut self, writer: &mut BatchWriter, in_progress: MigrationInProgress) -> Result<()> {
        writer.insert(self.keyspace(), MIGRATION_IN_PROGRESS, Rkyv::serialize(&in_progress)?);
        self.in_progress = Some(in_progress);
        Ok(())
    }

    /// Records `last` as the store's last migration, which ends the one in progress
    pub(crate) fn end_migration(&mut self, writer: &mut BatchWriter, last: LastMigration) -> Result<()> {
        writer.insert(self.keyspace(), LAST_MIGRATION, Rkyv::serialize(&last)?);
        writer.remove(self.keyspace(), MIGRATION_IN_PROGRESS);
        self.last_migration = Some(last);
        self.in_progress = None;
        Ok(())
    }

    /// Forgets the migration in progress, whose ids hold nothing any more, and hands its ids back: they were the last
    /// ones taken, unless something took more since, and then they're left unused
    pub(crate) fn abandon_migration(&mut self, writer: &mut BatchWriter) {
        let Some(in_progress) = self.in_progress.take() else {
            return;
        };
        writer.remove(self.keyspace(), MIGRATION_IN_PROGRESS);
        let ids = in_progress.ids.iter().map(|(id, _)| u32::from(*id));
        if let (Some(lowest), Some(highest)) = (ids.clone().min(), ids.max())
            && self.next_id == highest + 1
        {
            self.next_id = lowest;
            self.record_next_id(writer);
        }
    }

    pub(crate) fn pre_migration_backup(&self) -> Option<&PreMigrationBackup> {
        self.pre_migration_backup.as_ref()
    }

    pub(crate) fn record_backup(&mut self, writer: &mut BatchWriter, backup: PreMigrationBackup) -> Result<()> {
        writer.insert(self.keyspace(), PRE_MIGRATION_BACKUP, Rkyv::serialize(&backup)?);
        self.pre_migration_backup = Some(backup);
        Ok(())
    }

    /// Forgets the pre-migration backup once an open has succeeded, since the store can change from then on
    pub(crate) fn forget_backup(&mut self, writer: &mut BatchWriter) {
        if self.pre_migration_backup.take().is_some() {
            writer.remove(self.keyspace(), PRE_MIGRATION_BACKUP);
        }
    }

    /// Records `entry` for `space`, owing a sweep when it replaces one in `shared` under another id or tree
    pub(crate) fn place(&mut self, writer: &mut BatchWriter, space: &str, entry: SpaceEntry) -> Result<()> {
        writer.insert(self.keyspace(), format!("{SPACE}{space}"), Rkyv::serialize(&entry)?);
        if let Some(replaced) = self.spaces.insert(space.to_owned(), entry.clone())
            && replaced.tree == SHARED_TREE
            && replaced.location() != entry.location()
        {
            self.owe_sweep(writer);
        }
        Ok(())
    }

    /// Drops the entry of `space`, whose rows `finish` then frees
    pub(crate) fn forget(&mut self, writer: &mut BatchWriter, space: &str) {
        writer.remove(self.keyspace(), format!("{SPACE}{space}"));
        if self.spaces.remove(space).is_some_and(|forgotten| forgotten.tree == SHARED_TREE) {
            self.owe_sweep(writer);
        }
    }

    /// Whether `shared` may hold rows under an id no space there has
    pub(crate) fn sweep_owed(&self) -> bool {
        self.sweep_owed
    }

    /// Owes `finish` a sweep of `shared`, in the write that may leave rows there under an id no space has
    pub(crate) fn owe_sweep(&mut self, writer: &mut BatchWriter) {
        if !self.sweep_owed {
            writer.insert(self.keyspace(), SWEEP_OWED, []);
            self.sweep_owed = true;
        }
    }

    pub(crate) fn sweep_done(&mut self, writer: &mut BatchWriter) {
        writer.remove(self.keyspace(), SWEEP_OWED);
        self.sweep_owed = false;
    }

    /// Owes a rebuild by `derivation`
    pub(crate) fn queue_rebuild(&mut self, writer: &mut BatchWriter, derivation: &str) {
        writer.insert(self.keyspace(), rebuild_key(derivation), []);
        self.rebuilds.insert(derivation.to_owned());
    }

    /// Drops every rebuild owed by a derivation no entry names any more, since no space would wait for it, and the
    /// derivation may be gone
    pub(crate) fn drop_unneeded_rebuilds(&mut self, writer: &mut BatchWriter) {
        let named: BTreeSet<&str> = self.spaces.values().filter_map(|entry| entry.derived_by.as_deref()).collect();
        let unneeded: Vec<String> =
            self.rebuilds.iter().filter(|derivation| !named.contains(derivation.as_str())).cloned().collect();
        for derivation in unneeded {
            writer.remove(self.keyspace(), rebuild_key(&derivation));
            self.rebuilds.remove(&derivation);
        }
    }

    pub(crate) fn record_tree(&mut self, writer: &mut BatchWriter, tree: &str, settings: &Dedicated) -> Result<()> {
        writer.insert(self.keyspace(), format!("{TREE}{tree}"), Rkyv::serialize(settings)?);
        self.trees.insert(tree.to_owned(), settings.clone());
        Ok(())
    }

    pub(crate) fn forget_tree(&mut self, writer: &mut BatchWriter, tree: &str) {
        writer.remove(self.keyspace(), format!("{TREE}{tree}"));
        self.trees.remove(tree);
    }
}

/// Fails unless `stored`, the store's `meta_format`, is the format this build knows
fn check_format(stored: &[u8]) -> Result<()> {
    let format = <[u8; 4]>::try_from(stored).map(u32::from_be_bytes).context("The store's `meta_format` isn't 4 bytes")?;
    ensure!(
        format == FORMAT,
        "This store is in format {format}, which this build doesn't know. It was written by a newer kerros."
    );
    Ok(())
}

/// The settings every recorded tree was created with, read through `tx`
pub(crate) fn recorded_trees(tx: &impl Readable, database: &OptimisticTxDatabase) -> Result<HashMap<String, Dedicated>> {
    let meta = database.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?;
    let mut trees = HashMap::new();
    for guard in tx.prefix(database, &meta, TREE) {
        let (key, value) = guard.into_inner()?;
        let tree = std::str::from_utf8(&key[TREE.len()..]).context("A tree name isn't UTF-8")?;
        trees.insert(tree.to_owned(), decode_settings(tree, &value)?);
    }
    Ok(trees)
}

fn decode_settings(tree: &str, stored: &[u8]) -> Result<Dedicated> {
    Rkyv::deserialize_untrusted::<Dedicated>(stored)
        .with_context(|| format!("The recorded settings of the tree `{tree}` don't read"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use anyhow::Result;
    use fjall::{KeyspaceCreateOptions, OptimisticTxDatabase};

    use super::*;

    fn plain(dir: &Path) -> Result<OptimisticTxDatabase> {
        Ok(OptimisticTxDatabase::builder(dir).open()?)
    }

    fn insert(db: &OptimisticTxDatabase, keyspace: &str, key: &str, value: &[u8]) -> Result<()> {
        db.keyspace(keyspace, KeyspaceCreateOptions::default)?.inner().insert(key, value)?;
        Ok(())
    }

    fn format_of(db: &OptimisticTxDatabase) -> Result<Option<Vec<u8>>> {
        let meta = db.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?;
        Ok(Readable::get(&NoTx, &meta, META_FORMAT)?.map(|format| format.to_vec()))
    }

    fn keyspaces(db: &OptimisticTxDatabase) -> Vec<String> {
        let mut names: Vec<String> = db.list_keyspace_names().iter().map(ToString::to_string).collect();
        names.sort();
        names
    }

    fn refusal(dir: &Path, db: &OptimisticTxDatabase) -> String {
        format!("{:#}", Meta::open(db, dir).err().expect("the store is refused"))
    }

    /// Opens the store at `dir`, which has to be fresh, and creates it
    fn create(dir: &Path, db: &OptimisticTxDatabase) -> Result<()> {
        let mut meta = Meta::open(db, dir)?;
        assert!(meta.fresh && meta.spaces().count() == 0, "the store is fresh");
        meta.create(db, None)?;
        Ok(())
    }

    #[test]
    fn a_fresh_store_is_only_written_when_its_created() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = plain(dir.path())?;
        drop(Meta::open(&db, dir.path())?);
        assert!(keyspaces(&db).is_empty(), "opening writes nothing");

        create(dir.path(), &db)?;
        assert_eq!(format_of(&db)?, Some(1u32.to_be_bytes().to_vec()));
        let meta = Meta::open(&db, dir.path())?;
        assert!(!meta.fresh && meta.last_migration().is_none());
        Ok(())
    }

    #[test]
    fn a_creation_cut_short_before_its_first_write_is_still_fresh() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = plain(dir.path())?;
        db.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?;
        create(dir.path(), &db)?;
        assert_eq!(format_of(&db)?, Some(1u32.to_be_bytes().to_vec()));
        Ok(())
    }

    /// Writes a layout to an empty folder
    type Fill = fn(&OptimisticTxDatabase) -> Result<()>;

    /// Every way a folder can hold data that isn't a store in this format, each built by its `Fill`, is refused, and
    /// nothing is written
    #[test]
    fn data_that_isnt_a_store_in_this_format_is_refused_untouched() -> Result<()> {
        let not_a_store = |dir: &Path| format!("This folder holds data, but it isn't a kerros store: {}", dir.display());
        let layouts: [(&str, Fill); 5] = [
            ("a keyspace per space, with a registry of their own", |db| {
                insert(db, "pages/pages", "a", b"1")?;
                insert(db, "registry", "pages/pages", b"1")
            }),
            ("`shared` and dedicated trees, with a meta keyspace by another name", |db| {
                insert(db, "shared", "\0\0a", b"1")?;
                insert(db, "space#1", "a", b"1")?;
                insert(db, "store_meta", "next_space_id", &2u32.to_be_bytes())
            }),
            ("a `meta` with records but no format", |db| insert(db, META_KEYSPACE, "next_space_id", &1u32.to_be_bytes())),
            ("an empty `meta` beside other keyspaces", |db| {
                db.keyspace(META_KEYSPACE, KeyspaceCreateOptions::default)?;
                insert(db, "shared", "a", b"1")
            }),
            ("a `meta` with a format that doesn't read", |db| insert(db, META_KEYSPACE, META_FORMAT, b"1")),
        ];
        for (layout, fill) in layouts {
            let dir = tempfile::tempdir()?;
            let db = plain(dir.path())?;
            fill(&db)?;
            let before = keyspaces(&db);
            let refused = refusal(dir.path(), &db);
            match layout.contains("doesn't read") {
                true => assert!(refused.starts_with("The store's `meta_format` isn't 4 bytes"), "{layout}: {refused}"),
                false => assert_eq!(refused, not_a_store(dir.path()), "{layout}"),
            }
            assert_eq!(keyspaces(&db), before, "{layout}: nothing was written");
            if db.keyspace_exists(META_KEYSPACE) {
                assert_ne!(format_of(&db)?, Some(FORMAT.to_be_bytes().to_vec()), "{layout}: no format was written");
            }
        }
        Ok(())
    }

    #[test]
    fn a_newer_format_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = plain(dir.path())?;
        insert(&db, META_KEYSPACE, META_FORMAT, &2u32.to_be_bytes())?;
        assert_eq!(
            refusal(dir.path(), &db),
            "This store is in format 2, which this build doesn't know. It was written by a newer kerros."
        );
        Ok(())
    }
}
