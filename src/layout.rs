//! Where every space's rows live, kept so as spaces are added and moved. A space has a 2-byte id and lives in one of
//! the trees: `shared`, which holds every [`Placement::Shared`] space, each key starting with its space's id, or
//! `space#{id}`, a dedicated space's own, whose keys have no id. Switching a space's placement copies it with the id put
//! in front of each key or taken off. The meta keyspace (see [`crate::meta`]) records it all, and its `space/` entry is
//! the only thing naming a space's tree. A composite space's parts are recorded as `{space}.{part}`, and space names
//! hold no `.`, so every entry names the space it belongs to.
//!
//! An open first places the store in its history and checks it there, reading only (see `startup`), then runs the
//! migrations still pending (see `migrate`). Staging then [`place`](Layout::place)s every space, which only works out
//! where it will live. [`check`](Layout::check) compares the store with what's declared, refusing a space stored as
//! another type or stored and no longer declared, since changing or dropping one is a migration's to do. Only then does
//! [`apply`](Layout::apply) record the spaces.
//!
//! A derived space, one a derivation can always rebuild, never needs a migration. Stored as another type, it's emptied
//! under a fresh id, and no longer declared, it's dropped. A new or emptied one owes a rebuild, which a `rebuild/`
//! record in the same write keeps until the app starts it, and so does one that keeps rows its derivation didn't build.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bytesize::ByteSize;
use fjall::{Guard, KeyspaceCreateOptions, OptimisticTxDatabase, OptimisticTxKeyspace, PersistMode};
use log::{info, warn};

use crate::batch::{BatchWriter, MIGRATION_BATCH_BYTES, advance, read_batch, remove_range};
use crate::crash::{CrashPoint, reached};
use crate::estimate::estimate_shared;
use crate::meta::{Location, META_KEYSPACE, Meta, SHARED_TREE, SpaceEntry, dedicated_tree, is_dedicated_tree};
use crate::migration::{MigrationDecl, OpDecl};
use crate::placement::{Dedicated, Placement};
use crate::prefix::prefix_bounds;
use crate::space::{RawSpace, ensure_storable, storable};
use crate::space_type::Declared;
use crate::{NoTx, Readable, WRITE_BUFFER_CAP, shown_bytes};

mod migrate;
mod startup;

pub use migrate::{MigrationRunner, runner};
pub(crate) use startup::{Listed, Startup};

pub(crate) struct Layout {
    database: OptimisticTxDatabase,
    meta: Meta,
    /// The trees opened so far
    trees: HashMap<String, OptimisticTxKeyspace>,
    /// Every space declared so far by its full name, with its type
    declared: BTreeMap<String, Declared>,
    /// The full names of the parts placed so far, a space of one part being its own
    parts: HashSet<String>,
    /// Every part placed so far, in order, with what [`apply`](Self::apply) does for it
    placed: Vec<Placed>,
    /// The settings `shared` is created with
    shared: Dedicated,
    /// The store's directory, which a move checks for free space
    path: PathBuf,
}

/// A space as an open expects the store to hold it: from staging, or from the history at the store's position
struct Expected {
    hash: u128,
    type_name: String,
    derived: bool,
}

/// A part staging placed, which `apply` records, moves or only hands its tree
struct Placed {
    name: String,
    /// Its entry as the store has it, or `None` for a new part
    recorded: Option<SpaceEntry>,
    /// Its entry once it's placed, under a fresh id when it's new or emptied
    entry: SpaceEntry,
    /// The settings its tree is created with
    settings: Dedicated,
    raw: RawSpace,
}

impl Placed {
    /// Its entry as the store has it, unless the part starts empty under a fresh id
    fn kept(&self) -> Option<&SpaceEntry> {
        self.recorded.as_ref().filter(|recorded| recorded.id == self.entry.id)
    }
}

/// The full name of the space the entry `name` belongs to, which is `name` itself unless it's a part. Neither a space's
/// name nor a part's holds a `/`, so the namespace ends at the last one, and it can hold a `.` of its own.
fn space_of(name: &str) -> &str {
    let start = name.rfind('/').map_or(0, |slash| slash + 1);
    name[start..].find('.').map_or(name, |dot| &name[..start + dot])
}

impl Layout {
    /// Loads the layout of the store at `path`, whose `database` is open, reading only. Anything that isn't a store in
    /// this format is refused (see [`Meta::open`]).
    pub(crate) fn open(database: &OptimisticTxDatabase, path: &Path, shared_memtable_size: u64) -> Result<Self> {
        Ok(Self {
            meta: Meta::open(database, path)?,
            database: database.clone(),
            trees: HashMap::new(),
            declared: BTreeMap::new(),
            parts: HashSet::new(),
            placed: Vec::new(),
            shared: Dedicated::shared(shared_memtable_size),
            path: path.to_owned(),
        })
    }

    /// A copy of this layout with nothing placed yet, which staging can place spaces in to find out whether they stage
    /// at all and whether their moves can be made, and which is thrown away
    pub(crate) fn dry(&self) -> Self {
        Self {
            database: self.database.clone(),
            meta: self.meta.clone(),
            trees: HashMap::new(),
            declared: BTreeMap::new(),
            parts: HashSet::new(),
            placed: Vec::new(),
            shared: self.shared.clone(),
            path: self.path.clone(),
        }
    }

    /// Works out where the part `name`, a full name, of a space `declared` as a type will live once
    /// [`apply`](Self::apply) has run: where `placement` puts it, under its recorded id or, for a new part or a derived
    /// one stored as another type, the next one. It writes nothing, and the space can't be read or written until
    /// `apply` has bound its tree.
    pub(crate) fn place(&mut self, name: &str, placement: Placement, declared: &Declared) -> Result<RawSpace> {
        if !self.parts.insert(name.to_owned()) {
            bail!("`{name}` is opened twice");
        }
        self.declared.entry(space_of(name).to_owned()).or_insert_with(|| declared.clone());
        let recorded = self.meta.entry(name).cloned();
        let kept = recorded.clone().filter(|recorded| recorded.hash == declared.hash || declared.derived_by.is_none());
        let id = match &kept {
            Some(kept) => kept.id,
            None => self.meta.new_id()?,
        };
        let (tree, settings) = self.wanted(&placement, id);
        let location = Location {
            tree,
            id,
        };
        let entry = match kept {
            Some(kept) => SpaceEntry {
                tree: location.tree.clone(),
                derived_by: declared.derived_by.clone(),
                ..kept
            },
            None => SpaceEntry::new(location.clone(), declared),
        };
        let raw = RawSpace::new(self.database.clone(), name, &location);
        self.placed.push(Placed {
            name: name.to_owned(),
            recorded,
            entry,
            settings,
            raw: raw.clone(),
        });
        Ok(raw)
    }

    /// Every space and part the store records, with where it lives and the type it's stored as, for the testkit to
    /// stage a store it has no schema for
    #[cfg(feature = "testkit")]
    pub(crate) fn recorded(&self) -> Result<Vec<(String, Placement, Declared)>> {
        self.meta
            .spaces()
            .map(|(name, entry)| {
                let placement = match entry.tree.as_str() {
                    SHARED_TREE => Placement::Shared,
                    tree => Placement::Dedicated(
                        self.meta
                            .settings(tree)
                            .with_context(|| format!("The tree `{tree}` of `{name}` has no settings"))?
                            .clone(),
                    ),
                };
                let declared = Declared {
                    hash: entry.hash,
                    type_name: entry.type_name.clone(),
                    derived_by: entry.derived_by.clone(),
                };
                Ok((name.to_owned(), placement, declared))
            })
            .collect()
    }

    /// Compares every recorded part with what staging declared, reading only, and fails naming each space that's
    /// stored as another type than it's declared as, stored and not declared, or stored with a part its type no longer
    /// opens. Changing, removing or discarding a space is a migration's to do, so its rows are never dropped or read as
    /// another type unnoticed. A derived space is let through, since its derivation rebuilds it: emptied when it's
    /// declared derived as another type, and dropped when it was stored derived and isn't declared, along with any part
    /// of a derived space that's no longer opened.
    pub(crate) fn check(&self) -> Result<()> {
        let expected = self
            .declared
            .iter()
            .map(|(name, declared)| {
                let expected = Expected {
                    hash: declared.hash,
                    type_name: declared.type_name.clone(),
                    derived: declared.derived_by.is_some(),
                };
                (name.clone(), expected)
            })
            .collect();
        self.check_against(&expected, Some(&self.parts), &BTreeMap::new())?;
        self.check_moves(|_| false)
    }

    /// [`check_moves`](Self::check_moves) of every space that none of the `pending` migrations names, before they run.
    /// They leave such a space's rows as they are, so a move of it that would be refused once they've run is refused
    /// now, before the backup and the migrations write anything.
    pub(crate) fn check_moves_untouched_by(&self, pending: &[MigrationDecl]) -> Result<()> {
        let named: HashSet<&str> =
            pending.iter().flat_map(|migration| migration.ops).flat_map(|op| [Some(op.space), op.to]).flatten().collect();
        self.check_moves(|space| named.contains(space))
    }

    /// Refuses a move that would carry a key the tree it moves into can't hold, reading only, so it's refused before
    /// anything is written rather than partway through the move: an empty key can't leave `shared`, where the space's
    /// id comes before it, and a key of more than 65,533 bytes can't come into it
    fn check_moves(&self, skipped: impl Fn(&str) -> bool) -> Result<()> {
        let mut refusals = Vec::new();
        for part in self.placed.iter().filter(|part| !skipped(space_of(&part.name))) {
            let Some(kept) = part.kept().filter(|kept| kept.tree != part.entry.tree) else {
                continue;
            };
            let Some(source) = self.existing(&kept.tree)? else {
                continue;
            };
            if kept.tree == SHARED_TREE {
                if Readable::contains_key(&NoTx, &source, kept.location().prefix())? {
                    refusals.push(format!(
                        "`{}` holds a row under a key that encodes to nothing, like an empty string or `()`, which a tree \
                         of its own can't hold. Keep it in `shared`, or remove that row first.",
                        part.name
                    ));
                }
                continue;
            }
            for guard in Readable::iter(&NoTx, &self.database, &source) {
                let key = guard.key()?;
                if !storable(&[&kept.location().prefix()[..], &key].concat()) {
                    refusals.push(format!(
                        "`{}` holds a key of {} bytes, too long to move into `shared`, where its id comes before it. Keep it \
                         in a tree of its own, or remove that row first.",
                        part.name,
                        key.len()
                    ));
                    break;
                }
            }
        }
        match refusals.is_empty() {
            true => Ok(()),
            false => bail!(refusals.join("\n")),
        }
    }

    /// [`check`](Self::check) against the spaces `expected`, by full name. `opened` is every part staging opened, when
    /// it has, since only staging knows a space's parts. `squatted` is every name a pending migration adds or renames
    /// onto, with the migration and its op: a space stored under one and not expected is held to the migration's rule
    /// instead, which lets an empty one through for the migration to replace and refuses one with rows.
    fn check_against(
        &self,
        expected: &BTreeMap<String, Expected>,
        opened: Option<&HashSet<String>>,
        squatted: &BTreeMap<&str, (&MigrationDecl, &OpDecl)>,
    ) -> Result<()> {
        let mut refusals: BTreeMap<&str, String> = BTreeMap::new();
        for (name, entry) in self.meta.spaces() {
            let space = space_of(name);
            let refusal = match expected.get(space) {
                None => match squatted.get(space) {
                    Some((migration, op)) if self.holds_rows(&entry.location())? => {
                        migrate::squatter_refusal(migration, op, space, entry)
                    }
                    Some(_) => continue,
                    None if entry.derived_by.is_some() => continue,
                    None => format!(
                        "`{space}` is stored but not declared. Add a migration that removes or discards it, or declare it \
                         again."
                    ),
                },
                Some(expected) if expected.derived => continue,
                // Migrations never name a derived space, so only declaring it derived again or anew can change it
                Some(expected) if entry.hash != expected.hash && entry.derived_by.is_some() => format!(
                    "`{space}` is stored as `{}`, rebuilt by `{}`, but declared as `{}`, which nothing rebuilds. Declare \
                     it with `derived_by` again, or under a name of its own.",
                    entry.type_name,
                    entry.derived_by.as_deref().unwrap_or_default(),
                    expected.type_name
                ),
                Some(expected) if entry.hash != expected.hash => {
                    let stored = &entry.type_name;
                    match *stored == expected.type_name {
                        true => format!(
                            "`{space}` is stored as `{stored}`, which has changed since. Add a migration that changes it."
                        ),
                        false => format!(
                            "`{space}` is stored as `{stored}` but declared as `{}`. Add a migration that changes it.",
                            expected.type_name
                        ),
                    }
                }
                Some(_) if opened.is_some_and(|opened| !opened.contains(name)) && entry.derived_by.is_none() => format!(
                    "`{name}` is stored, but `{space}` as declared no longer opens it, like a held blob variant that was \
                     taken out. Declare it again, or add a migration that discards `{space}`."
                ),
                Some(_) => continue,
            };
            refusals.entry(space).or_insert(refusal);
        }
        if refusals.is_empty() {
            return Ok(());
        }
        bail!(refusals.into_values().collect::<Vec<_>>().join("\n"))
    }

    /// Does what staging worked out, once every check has passed and a fresh store is created: in one synced write it
    /// records the new and emptied parts with the rebuilds they owe, records each changed derivation with the rebuild a
    /// kept part owes when its derivation didn't build its rows (see `unbuilt`), and drops the derived parts no longer
    /// declared with the rebuilds no space needs any more. Then it moves the parts whose
    /// placement changed, and hands every part its tree.
    pub(crate) fn apply(&mut self) -> Result<()> {
        let placed = std::mem::take(&mut self.placed);
        let mut writer = self.meta_writer();
        // The spaces each derivation rebuilt before this open, by derivation
        let mut rebuilt: HashMap<String, HashSet<String>> = HashMap::new();
        for (name, entry) in self.meta.spaces() {
            if let Some(derivation) = &entry.derived_by {
                rebuilt.entry(derivation.clone()).or_default().insert(space_of(name).to_owned());
            }
        }
        for part in &placed {
            match part.kept() {
                Some(kept) => {
                    if kept.derived_by != part.entry.derived_by {
                        let entry = SpaceEntry {
                            derived_by: part.entry.derived_by.clone(),
                            ..kept.clone()
                        };
                        self.meta.place(&mut writer, &part.name, entry)?;
                    }
                    if let Some(derivation) = &part.entry.derived_by
                        && self.unbuilt(part, kept, &rebuilt)?
                    {
                        info!("`{}` keeps its rows, but {derivation} didn't build them, so it owes a rebuild", part.name);
                        self.meta.queue_rebuild(&mut writer, derivation);
                    }
                }
                None => {
                    if let Some(recorded) = &part.recorded {
                        info!("Emptying `{}`, stored as `{}`, for its derivation to rebuild", part.name, recorded.type_name);
                    }
                    self.add(part, &mut writer)?;
                    if let Some(derivation) = &part.entry.derived_by {
                        self.meta.queue_rebuild(&mut writer, derivation);
                    }
                }
            }
        }
        // Every part `check` let through without opening it is a derived one that's dropped
        let dropped: Vec<String> = self
            .meta
            .spaces()
            .map(|(name, _)| name)
            .filter(|name| !self.parts.contains(*name))
            .map(str::to_owned)
            .collect();
        for name in dropped {
            info!("Dropping `{name}`, a derived space that's no longer declared");
            self.meta.forget(&mut writer, &name);
        }
        self.meta.drop_unneeded_rebuilds(&mut writer);
        if !writer.is_empty() {
            self.meta.record_next_id(&mut writer);
            self.commit_meta(writer)?;
            reached(CrashPoint::Staged)?;
        }

        for part in &placed {
            if let Some(kept) = part.kept()
                && kept.tree != part.entry.tree
            {
                self.move_space(part, &kept.location())?;
            }
        }
        for part in &placed {
            part.raw.bind(self.tree(&part.entry.tree, &part.settings, &part.name)?);
        }
        Ok(())
    }

    /// Whether the derived `part`, which keeps its recorded entry `kept`, holds rows its derivation didn't build, and
    /// that nothing else will have it rebuild: it was plain, so other code wrote them, or its derivation changed to one
    /// that already rebuilt another space here, whose fingerprint won't change the way a renamed derivation's does, or
    /// its tree of its own is gone, so it would start empty. `rebuilt` is the spaces each derivation rebuilt before this
    /// open.
    fn unbuilt(&self, part: &Placed, kept: &SpaceEntry, rebuilt: &HashMap<String, HashSet<String>>) -> Result<bool> {
        let Some(derivation) = &part.entry.derived_by else {
            return Ok(false);
        };
        let space = space_of(&part.name);
        let changed = match &kept.derived_by {
            None => true,
            Some(old) => {
                old != derivation && rebuilt.get(derivation).is_some_and(|spaces| spaces.iter().any(|other| other != space))
            }
        };
        Ok(changed || (kept.tree != SHARED_TREE && self.existing(&kept.tree)?.is_none()))
    }

    /// The meta keyspace, which exists once [`apply`](Self::apply) has run
    pub(crate) fn meta_keyspace(&self) -> &OptimisticTxKeyspace {
        self.meta.keyspace()
    }

    /// The tree `placement` puts the space `id` in, and the settings the tree is created with
    fn wanted(&self, placement: &Placement, id: u16) -> (String, Dedicated) {
        match placement {
            Placement::Shared => (SHARED_TREE.to_owned(), self.shared.clone()),
            Placement::Dedicated(dedicated) => (dedicated_tree(id), dedicated.clone()),
        }
    }

    /// The handle of the recorded `tree`, created with its recorded settings if it's missing. It warns once when
    /// they aren't the `wanted` ones `name` asks for, since a tree keeps the settings it was created with.
    fn tree(&mut self, tree: &str, wanted: &Dedicated, name: &str) -> Result<OptimisticTxKeyspace> {
        if let Some(keyspace) = self.trees.get(tree) {
            return Ok(keyspace.clone());
        }
        let created =
            self.meta.settings(tree).with_context(|| format!("The tree `{tree}` of `{name}` has no recorded settings"))?;
        if created != wanted {
            let asker = match tree {
                SHARED_TREE => "the config".to_owned(),
                _ => format!("`{name}`"),
            };
            warn!(
                "The tree `{tree}` was created with {created:?}, but {asker} asks for {wanted:?}. A tree keeps the settings \
                 it was created with, so it goes on with those. A dedicated space takes new ones when it's switched to \
                 `Placement::Shared` for one release and back."
            );
        }
        let created = created.clone();
        let keyspace = self.database.keyspace(tree, || created.create_options())?;
        self.trees.insert(tree.to_owned(), keyspace.clone());
        Ok(keyspace)
    }

    /// The handle of `tree` if it exists, without creating it
    fn existing(&self, tree: &str) -> fjall::Result<Option<OptimisticTxKeyspace>> {
        if let Some(keyspace) = self.trees.get(tree) {
            return Ok(Some(keyspace.clone()));
        }
        if !self.database.keyspace_exists(tree) {
            return Ok(None);
        }
        // It exists, so the options are never used
        self.database.keyspace(tree, KeyspaceCreateOptions::default).map(Some)
    }

    /// Deletes `tree` if it exists, at once and whatever it holds
    fn drop_tree(&mut self, tree: &str) -> fjall::Result<()> {
        self.trees.remove(tree);
        if let Some(keyspace) = self.existing(tree)? {
            self.database.inner().delete_keyspace(keyspace.inner().clone())?;
        }
        Ok(())
    }

    fn meta_writer(&self) -> BatchWriter {
        BatchWriter::new(&self.database, MIGRATION_BATCH_BYTES)
    }

    /// Commits the meta changes in `writer` and syncs them before anything depends on them
    fn commit_meta(&self, mut writer: BatchWriter) -> fjall::Result<()> {
        writer.commit()?;
        self.database.persist(PersistMode::SyncAll)
    }

    /// Records the settings of `shared` before it's first created
    fn record_shared(&mut self) -> Result<()> {
        if self.meta.settings(SHARED_TREE).is_none() {
            let mut writer = self.meta_writer();
            self.meta.record_tree(&mut writer, SHARED_TREE, &self.shared)?;
            self.commit_meta(writer)?;
        }
        Ok(())
    }

    /// Batches the record of the new `part` through `writer`, clearing anything its id or tree could hold first
    fn add(&mut self, part: &Placed, writer: &mut BatchWriter) -> Result<()> {
        let SpaceEntry {
            id,
            tree,
            ..
        } = &part.entry;
        if tree == SHARED_TREE {
            self.record_shared()?;
        }
        // No entry has had the id, so nothing under it is kept, and a new space always starts empty
        if let Some(shared) = self.existing(SHARED_TREE)? {
            remove_range(&self.database, &shared, prefix_bounds(id.to_be_bytes().to_vec()))?;
        }
        if tree != SHARED_TREE {
            self.drop_tree(tree)?;
            self.meta.record_tree(writer, tree, &part.settings)?;
        }
        self.meta.place(writer, &part.name, part.entry.clone())
    }

    /// Moves `part` `from` where its recorded entry says it lives to where it's placed, a tree created with its settings
    /// when it's dedicated. Its entry names where it was until the commit, so a move cut short before it leaves the
    /// space there, and starts again from a clean target on the next open.
    fn move_space(&mut self, part: &Placed, from: &Location) -> Result<()> {
        let (name, settings) = (part.name.as_str(), &part.settings);
        let to = part.entry.location();
        let source = self.existing(&from.tree)?;

        // 1. Room for the copy
        let size = self.size_of(std::slice::from_ref(from))?;
        check_room(&self.path, size, |needed, free| {
            format!(
                "Moving `{name}` needs {needed} free for a copy of its {}, but `{}` has {free}. Free some disk space, or \
                 switch the space's placement back.",
                ByteSize(size),
                self.path.display()
            )
        })?;
        info!("Moving `{name}` from `{}` to `{}` ({} on disk)", from.tree, to.tree, ByteSize(size));

        // 2. A clean target, since anything there can only be an earlier attempt's partial copy
        let target = match to.tree.as_str() {
            SHARED_TREE => {
                self.record_shared()?;
                // A copy cut short and then switched back leaves rows under an id its entry doesn't place in `shared`
                self.owe_sweep()?;
                let shared = self.tree(SHARED_TREE, settings, name)?;
                let left = remove_range(&self.database, &shared, prefix_bounds(to.prefix().to_vec()))?;
                if left > 0 {
                    info!("Removed {left} rows an earlier move of `{name}` left in `{SHARED_TREE}`");
                }
                shared
            }
            _ => {
                self.drop_tree(&to.tree)?;
                self.database.keyspace(&to.tree, || settings.create_options())?
            }
        };

        // 3. Every row, in key order, with the last batch left for the commit
        let mut writer = BatchWriter::new(&self.database, MIGRATION_BATCH_BYTES);
        if let Some(source) = &source {
            self.copy(name, (from, &to), (source, &target), &mut writer, size)?;
        }
        reached(CrashPoint::Copied)?;

        // 4. The commit, synced before anything is freed, since deleting a tree takes effect on disk at once
        if to.tree != SHARED_TREE {
            self.meta.record_tree(&mut writer, &to.tree, settings)?;
        }
        self.meta.place(&mut writer, name, part.entry.clone())?;
        writer.commit()?;
        reached(CrashPoint::Committed)?;
        self.database.persist(PersistMode::SyncAll)?;
        reached(CrashPoint::Synced)?;

        // 5. The source. A dedicated one goes at once, and `finish` sweeps the rows a shared one leaves.
        if from.tree != SHARED_TREE {
            self.drop_tree(&from.tree)?;
        }
        info!("Moved `{name}` to `{}`", to.tree);
        Ok(())
    }

    /// About how many bytes the spaces at `locations` take together: each dedicated tree's own size and in `shared` each
    /// space's estimated share, which only count what's flushed, plus every memtable's bytes once, which bound the
    /// writes that aren't. Without an estimate, the shared ones count as all of `shared`.
    fn size_of(&self, locations: &[Location]) -> fjall::Result<u64> {
        if locations.is_empty() {
            return Ok(0);
        }
        let mut size = self.database.inner().write_buffer_size();
        let mut shared_ids = BTreeSet::new();
        for location in locations {
            if location.tree == SHARED_TREE {
                shared_ids.insert(location.id);
            } else if let Some(tree) = self.existing(&location.tree)? {
                size = size.saturating_add(tree.inner().disk_space());
            }
        }
        let Some(shared) = self.existing(SHARED_TREE)?.filter(|_| !shared_ids.is_empty()) else {
            return Ok(size);
        };
        let only = match shared_ids.len() {
            1 => shared_ids.first().copied(),
            _ => None,
        };
        let shared_size = match estimate_shared(&shared, &self.meta.ids_in(SHARED_TREE), only) {
            Some(estimates) => shared_ids
                .iter()
                .map(|id| estimates.get(id).map_or(0, |estimate| estimate.bytes))
                .fold(0, u64::saturating_add),
            None => shared.inner().disk_space(),
        };
        Ok(size.saturating_add(shared_size))
    }

    /// Copies every row `from` holds in `source` into `target` through `writer`, with the scope `to` stores before each
    /// key in place of the one `from` does, committing every batch but the last
    fn copy(
        &self,
        name: &str,
        (from, to): (&Location, &Location),
        (source, target): (&OptimisticTxKeyspace, &OptimisticTxKeyspace),
        writer: &mut BatchWriter,
        size: u64,
    ) -> Result<()> {
        let database = &self.database;
        let (from_scope, to_scope) = (from.scope(), to.scope());
        let mut range = prefix_bounds(from_scope.clone());
        let mut progress = Progress::new(format!("Moving `{name}`"), "copied", size);
        loop {
            let batch = read_batch(&database.read_tx(), database, source, &range, MIGRATION_BATCH_BYTES)?;
            let Some((last, _)) = batch.last() else {
                return Ok(());
            };
            let last = last.clone();
            for (key, value) in batch {
                progress.add(key.len() + value.len());
                let stored = [&to_scope[..], &key[from_scope.len()..]].concat();
                ensure_storable(&stored, &to.tree)?;
                writer.insert(target, stored, value);
            }
            if !advance(&database.read_tx(), database, source, &mut range, &last)? {
                return Ok(());
            }
            writer.commit()?;
            reached(CrashPoint::Copying)?;
            progress.log();
        }
    }

    /// Cleans up what no space has once they're all placed, in an order that a rerun repeats or skips each step of: the
    /// records of the trees no entry names go, with the record of the backup taken before this open's migrations, since
    /// the store can change from here on, then those trees, then the rows of every id in `shared` that no space there
    /// has. Those are only ever what moves and migrations leave behind, since every recorded space is declared by now.
    pub(crate) fn finish(&mut self) -> Result<()> {
        let named: HashSet<String> =
            self.meta.spaces().map(|(_, entry)| entry.tree.clone()).chain([SHARED_TREE.to_owned()]).collect();
        let unnamed: Vec<String> =
            self.meta.trees().map(|(tree, _)| tree.to_owned()).filter(|tree| !named.contains(tree)).collect();
        let mut writer = self.meta_writer();
        for tree in unnamed {
            self.meta.forget_tree(&mut writer, &tree);
        }
        self.meta.forget_backup(&mut writer);
        if !writer.is_empty() {
            self.commit_meta(writer)?;
        }
        reached(CrashPoint::Unrecorded)?;

        for tree in self.database.list_keyspace_names() {
            if &*tree == META_KEYSPACE || named.contains(&*tree) {
                continue;
            }
            if is_dedicated_tree(&tree) {
                info!("Dropping the tree `{tree}`, which no space lives in");
                self.drop_tree(&tree)?;
            } else {
                warn!("The keyspace `{tree}` isn't part of the store's layout, so it's left alone");
            }
        }
        reached(CrashPoint::TreesDropped)?;

        if self.meta.sweep_owed() {
            self.sweep_shared()?;
            reached(CrashPoint::Swept)?;
            let mut writer = self.meta_writer();
            self.meta.sweep_done(&mut writer);
            self.commit_meta(writer)?;
        }
        self.warn_of_memtables();
        Ok(())
    }

    /// Writes that `shared` is owed a sweep, before anything can leave rows there that no entry names
    fn owe_sweep(&mut self) -> Result<()> {
        if !self.meta.sweep_owed() {
            let mut writer = self.meta_writer();
            self.meta.owe_sweep(&mut writer);
            self.commit_meta(writer)?;
        }
        Ok(())
    }

    /// Removes the rows of every id in `shared` that no space there has: a moved, removed or emptied space's, or an
    /// earlier move's partial copy. It seeks once per id it finds, so it only runs when a change owed it.
    fn sweep_shared(&mut self) -> Result<()> {
        let Some(shared) = self.existing(SHARED_TREE)? else {
            return Ok(());
        };
        let assigned = self.meta.ids_in(SHARED_TREE);
        let mut start = Bound::Unbounded;
        loop {
            let first = Readable::range(&NoTx, &self.database, &shared, (start.clone(), Bound::Unbounded)).next();
            let Some(key) = first.map(Guard::key).transpose()? else {
                return Ok(());
            };
            let Some(id) = key.first_chunk::<2>().map(|id| u16::from_be_bytes(*id)) else {
                warn!("Removing the key {} from `{SHARED_TREE}`, which is too short to belong to a space", shown_bytes(&key));
                remove_range(&self.database, &shared, (Bound::Included(key.to_vec()), Bound::Included(key.to_vec())))?;
                start = Bound::Excluded(key.to_vec());
                continue;
            };
            let under_id = prefix_bounds(id.to_be_bytes().to_vec());
            if !assigned.contains(&id) {
                let removed = remove_range(&self.database, &shared, under_id.clone())?;
                info!("Removed {removed} rows of the space id {id} from `{SHARED_TREE}`, where no space has it any more");
            }
            // The next key past the id's can be one too short to have an id, like `[1]` after the id `[0, 255]`
            match under_id.1 {
                Bound::Excluded(next) => start = Bound::Included(next),
                _ => return Ok(()),
            }
        }
    }

    /// Warns when the memtables of every tree in use can hold more than the write buffer that migrations, moves and
    /// backups wait under, since their batches would then keep waiting for memtables to rotate
    fn warn_of_memtables(&self) {
        let used: HashSet<&str> = self.meta.spaces().map(|(_, entry)| entry.tree.as_str()).collect();
        let total: u64 =
            self.meta.trees().filter(|(tree, _)| used.contains(tree)).map(|(_, settings)| settings.memtable_size()).sum();
        if total > WRITE_BUFFER_CAP {
            warn!(
                "The trees' memtables come to {} together, over the {} write buffer that migrations, moves and backups \
                 wait under, so their batches can wait for memtables to rotate. Lower the shared memtable size or a \
                 dedicated space's.",
                ByteSize(total),
                ByteSize(WRITE_BUFFER_CAP)
            );
        }
    }
}

/// Fails unless the store's directory has room for a copy of `size` bytes, and half that again for the journal and
/// compactions. `refusal` says why, given the bytes needed and the bytes free.
fn check_room(path: &Path, size: u64, refusal: impl FnOnce(ByteSize, ByteSize) -> String) -> Result<()> {
    let needed = size.saturating_add(size / 2);
    let free = fs4::available_space(path).with_context(|| format!("Checking the free space in `{}`", path.display()))?;
    #[cfg(feature = "testkit")]
    let free = crate::testkit::probe::checking_room(size, free);
    if free < needed {
        bail!(refusal(ByteSize(needed), ByteSize(free)));
    }
    Ok(())
}

/// How a copy is going, logged every gigabyte or ten seconds as what `doing` says, and the bytes `done` so far
struct Progress {
    doing: String,
    done: &'static str,
    size: u64,
    bytes: u64,
    logged_bytes: u64,
    logged_at: Instant,
}

impl Progress {
    const BYTES: u64 = 1024 * 1024 * 1024;
    const INTERVAL: Duration = Duration::from_secs(10);

    fn new(doing: String, done: &'static str, size: u64) -> Self {
        Self {
            doing,
            done,
            size,
            bytes: 0,
            logged_bytes: 0,
            logged_at: Instant::now(),
        }
    }

    fn add(&mut self, bytes: usize) {
        self.bytes += bytes as u64;
    }

    fn log(&mut self) {
        if self.bytes - self.logged_bytes < Self::BYTES && self.logged_at.elapsed() < Self::INTERVAL {
            return;
        }
        // The size is on disk, compressed, so the share of it done is only a guide
        let share = (self.bytes * 100).checked_div(self.size).unwrap_or(0).min(99);
        info!("{}: {} {}, about {share}% done", self.doing, ByteSize(self.bytes), self.done);
        self.logged_bytes = self.bytes;
        self.logged_at = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use anyhow::Result;
    use fjall::{Guard, KeyspaceCreateOptions, OptimisticTxDatabase, PersistMode, Slice};

    use crate::crash::{CRASH_AT, CrashPoint as Step};
    use crate::database::{SpaceGroup, StageSpace, open_test as open_with};
    use crate::meta::{Location, Meta, SpaceEntry};
    use crate::prelude::*;
    use crate::space_type::Declared;
    use crate::{
        BackupProgress, BackupSettings, BlobOptions, Database, DatabaseConfig, Dedicated, LargeBlobSpace, NoTx, Placement,
        Readable, RkyvSpace, SpaceType, StoreSpace,
    };

    /// More rows than one batch of a move takes, so a copy commits a batch before its last
    const ROWS: u32 = 5000;

    type Notes = StoreSpace<u32, Slice>;

    fn dedicated() -> Placement {
        Dedicated::new(1024 * 1024).into()
    }

    fn config(dir: &Path) -> DatabaseConfig {
        DatabaseConfig::new(dir)
    }

    /// Opens the store at `dir` with only `test/notes`, placed as `placement`
    fn open(dir: &Path, placement: Placement) -> Result<Database<Notes>> {
        open_with(config(dir), |group| Notes::stage(group, "notes", placement.clone()))
    }

    /// The error of an open that stops as if the process died at `step`
    fn crash<T>(step: Step, open: impl FnOnce() -> Result<T>) -> String {
        CRASH_AT.set(Some(step));
        let opened = open();
        CRASH_AT.set(None);
        let error = format!("{:#}", opened.err().expect("the open stops"));
        assert_eq!(error, format!("Crashed at {step:?}"));
        error
    }

    fn fill<S>(db: &Database<S>, space: &Notes, rows: u32) -> Result<()> {
        let mut tx = db.write_tx()?;
        for number in 0..rows {
            space.insert(&mut tx, number, Slice::from(&number.to_be_bytes()[..]))?;
        }
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        Ok(())
    }

    /// Checks `space` holds exactly what [`fill`] put in it
    fn assert_filled(space: &Notes, rows: u32) -> Result<()> {
        let mut expected = 0u32;
        for row in space.iter(&NoTx) {
            let (key, value) = row?;
            assert_eq!((key.get(), &value[..]), (expected, &expected.to_be_bytes()[..]));
            expected += 1;
        }
        assert_eq!(expected, rows);
        Ok(())
    }

    /// A store with `ROWS` rows in `test/notes`, placed as `placement`
    fn filled(placement: Placement) -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        let db = open(dir.path(), placement)?;
        fill(&db, &db, ROWS)?;
        Ok(dir)
    }

    /// The trees in the store at `db`, without the meta keyspace
    fn trees(db: &OptimisticTxDatabase) -> Vec<String> {
        let mut names: Vec<String> = db.list_keyspace_names().iter().map(ToString::to_string).collect();
        names.retain(|name| name != crate::meta::META_KEYSPACE);
        names.sort();
        names
    }

    /// How many rows `tree` holds, none when it doesn't exist
    fn len(db: &OptimisticTxDatabase, tree: &str) -> Result<u32> {
        if !db.keyspace_exists(tree) {
            return Ok(0);
        }
        let keyspace = db.keyspace(tree, KeyspaceCreateOptions::default)?;
        Ok(Readable::iter(&NoTx, db, &keyspace).count().try_into()?)
    }

    /// How many rows `shared` holds under each id, in id order
    fn ids(db: &OptimisticTxDatabase) -> Result<Vec<(u16, u32)>> {
        let mut ids: Vec<(u16, u32)> = Vec::new();
        if !db.keyspace_exists("shared") {
            return Ok(ids);
        }
        let keyspace = db.keyspace("shared", KeyspaceCreateOptions::default)?;
        for guard in Readable::iter(&NoTx, db, &keyspace) {
            let id = u16::from_be_bytes(guard.key()?[..2].try_into()?);
            match ids.last_mut() {
                Some((last, rows)) if *last == id => *rows += 1,
                _ => ids.push((id, 1)),
            }
        }
        Ok(ids)
    }

    /// The store at `dir` as fjall opens it, with nothing of kerros's run on it
    fn plain(dir: &Path) -> Result<OptimisticTxDatabase> {
        Ok(OptimisticTxDatabase::builder(dir).open()?)
    }

    #[test]
    fn a_move_cut_short_starts_again_from_a_clean_target() -> Result<()> {
        for (from, to, target) in [(Placement::Shared, dedicated(), "space#0"), (dedicated(), Placement::Shared, "shared")] {
            let dir = filled(from)?;
            crash(Step::Copying, || open(dir.path(), to.clone()));
            {
                let copied = len(&plain(dir.path())?, target)?;
                assert!(copied > 0 && copied < ROWS, "{copied} rows were copied into {target}");
            }

            let db = open(dir.path(), to)?;
            assert_filled(&db, ROWS)?;
            let fjall = db.fjall();
            assert_eq!(len(fjall, target)?, ROWS);
            assert_eq!(len(fjall, "shared")? + len(fjall, "space#0")?, ROWS, "the source is gone");
        }
        Ok(())
    }

    #[test]
    fn a_move_cut_short_and_switched_back_leaves_no_copy_behind() -> Result<()> {
        for (from, to) in [(Placement::Shared, dedicated()), (dedicated(), Placement::Shared)] {
            let dir = filled(from.clone())?;
            crash(Step::Copying, || open(dir.path(), to));

            let db = open(dir.path(), from.clone())?;
            assert_filled(&db, ROWS)?;
            let expected = match from {
                Placement::Shared => (vec!["shared".to_owned()], ROWS, 0),
                Placement::Dedicated(_) => (vec!["shared".to_owned(), "space#0".to_owned()], 0, ROWS),
            };
            let fjall = db.fjall();
            assert_eq!((trees(fjall), len(fjall, "shared")?, len(fjall, "space#0")?), expected);
        }
        Ok(())
    }

    #[test]
    fn a_move_whose_commit_was_lost_runs_again() -> Result<()> {
        for (from, to) in [(Placement::Shared, dedicated()), (dedicated(), Placement::Shared)] {
            let dir = filled(from)?;
            // Everything is copied, and the commit that names the new tree never landed
            crash(Step::Copied, || open(dir.path(), to.clone()));

            let db = open(dir.path(), to)?;
            assert_filled(&db, ROWS)?;
            assert_eq!(len(db.fjall(), "shared")? + len(db.fjall(), "space#0")?, ROWS);
        }
        Ok(())
    }

    #[test]
    fn a_move_committed_before_its_source_was_freed_frees_it_on_the_next_open() -> Result<()> {
        for step in [Step::Committed, Step::Synced] {
            for (from, to, source) in [(Placement::Shared, dedicated(), "shared"), (dedicated(), Placement::Shared, "space#0")] {
                let dir = filled(from)?;
                crash(step, || open(dir.path(), to.clone()));
                assert_eq!(len(&plain(dir.path())?, source)?, ROWS, "the source is still there");

                let db = open(dir.path(), to)?;
                assert_filled(&db, ROWS)?;
                assert_eq!(len(db.fjall(), source)?, 0, "the source is freed");
            }
        }
        Ok(())
    }

    #[test]
    fn a_copy_needs_room_for_itself_and_half_again() {
        let dir = tempfile::tempdir().unwrap();
        let refusal = |needed, free| format!("needs {needed}, has {free}");
        let error = super::check_room(dir.path(), u64::MAX / 2, refusal).unwrap_err().to_string();
        assert!(error.starts_with(&format!("needs {}", bytesize::ByteSize(u64::MAX / 2 + u64::MAX / 4))), "{error}");
        super::check_room(dir.path(), 0, refusal).unwrap();
    }

    #[test]
    fn a_finish_cut_short_finishes_on_the_next_open() -> Result<()> {
        for step in [Step::Unrecorded, Step::TreesDropped] {
            // A move out of `space#0` that committed but never dropped its source, which `finish` then has to
            let dir = filled(dedicated())?;
            crash(Step::Synced, || open(dir.path(), Placement::Shared));
            crash(step, || open(dir.path(), Placement::Shared));

            let db = open(dir.path(), Placement::Shared)?;
            assert_filled(&db, ROWS)?;
            assert_eq!((trees(db.fjall()), ids(db.fjall())?), (vec!["shared".to_owned()], vec![(0, ROWS)]));
            assert!(Meta::load(db.fjall())?.settings("space#0").is_none(), "the dropped tree's settings are forgotten");
        }
        Ok(())
    }

    /// `test/notes` in `shared` with 3 rows, and `test/drafts` dedicated and empty
    fn notes_and_drafts(group: &mut SpaceGroup) -> Result<(Notes, Notes)> {
        Ok((Notes::stage(group, "notes", Placement::Shared)?, Notes::stage(group, "drafts", dedicated())?))
    }

    #[test]
    fn an_undeclared_space_fails_the_open_and_leaves_the_store_as_it_was() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), notes_and_drafts)?;
            fill(&db, &db.0, 3)?;
        }

        let opened = open_with(config(dir.path()), |group| Notes::stage(group, "other", Placement::Shared));
        let error = format!("{:#}", opened.err().expect("the open fails"));
        let refusal = |space: &str| {
            format!(
                "`test/{space}` is stored but not declared. Add a migration that removes or discards it, or declare it again."
            )
        };
        assert_eq!(error, [refusal("drafts"), refusal("notes")].join("\n"));

        // `other` was never recorded, so the store opens with the code it was written by, and then with `other` added
        let db = open_with(config(dir.path()), notes_and_drafts)?;
        assert_filled(&db.0, 3)?;
        assert!(Meta::load(db.fjall())?.entry("test/other").is_none());
        drop(db);
        let db = open_with(config(dir.path()), |group| {
            let (notes, drafts) = notes_and_drafts(group)?;
            Ok((notes, drafts, Notes::stage(group, "other", Placement::Shared)?))
        })?;
        assert_eq!(db.2.raw().id(), 2);
        Ok(())
    }

    mod original {
        #[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, migrateable::HashedTypeDef)]
        #[cfg_attr(feature = "overseer", derive(zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type))]
        pub(super) struct Note {
            text: String,
        }
    }

    mod edited {
        #[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, migrateable::HashedTypeDef)]
        #[cfg_attr(feature = "overseer", derive(zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type))]
        pub(super) struct Note {
            text: String,
            edits: u32,
        }
    }

    /// Every keyspace of the store at `dir`, with every row it holds
    fn dump(dir: &Path) -> Result<BTreeMap<String, Vec<(Slice, Slice)>>> {
        let db = plain(dir)?;
        let mut dump = BTreeMap::new();
        for name in db.list_keyspace_names() {
            let keyspace = db.keyspace(&name, KeyspaceCreateOptions::default)?;
            let rows = Readable::iter(&NoTx, &db, &keyspace).map(Guard::into_inner).collect::<fjall::Result<_>>()?;
            dump.insert(name.to_string(), rows);
        }
        Ok(dump)
    }

    type Blobs = LargeBlobSpace<u32>;

    fn chunks() -> Dedicated {
        Dedicated::new(1024 * 1024).blob(BlobOptions::default())
    }

    /// The store as it was written: `notes` in `shared`, `drafts` dedicated, `blobs`, and the derived `index` in
    /// `shared` and `cache` dedicated. It hands out `notes` and `index`.
    fn as_written(group: &mut SpaceGroup) -> Result<(Notes, Notes)> {
        let notes = Notes::stage(group, "notes", Placement::Shared)?;
        Notes::stage(group, "drafts", dedicated())?;
        <Blobs as StageSpace>::stage(group, "blobs", chunks())?;
        let index = group.stage::<Notes, _>("index", Placement::Shared, Some("IndexV1"))?;
        group.stage::<Notes, _>("cache", dedicated(), Some("CacheV1"))?;
        Ok((notes, index))
    }

    /// `as_written` with `drafts` moved into `shared`, a new dedicated space, `index` stored as another type, `cache`
    /// gone, and `notes` declared by `notes`, all of which would write
    fn changed(group: &mut SpaceGroup, notes: impl Fn(&mut SpaceGroup) -> Result<()>) -> Result<()> {
        notes(group)?;
        Notes::stage(group, "drafts", Placement::Shared)?;
        <Blobs as StageSpace>::stage(group, "blobs", chunks())?;
        Notes::stage(group, "new", dedicated())?;
        group.stage::<RkyvSpace<u32, u64>, _>("index", Placement::Shared, Some("IndexV1"))?;
        Ok(())
    }

    #[test]
    fn a_refused_open_writes_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), as_written)?;
            fill(&db, &db.0, ROWS)?;
            fill(&db, &db.1, 3)?;
            assert_eq!(db.pending_rebuilds()?, ["CacheV1", "IndexV1"]);
        }
        {
            // An upload cut short, whose marker the next open that goes ahead sweeps: `blobs.staging` is id 4
            let db = plain(dir.path())?;
            let shared = db.keyspace("shared", KeyspaceCreateOptions::default)?;
            shared.inner().insert([&[0, 4][..], &[9; 16]].concat(), [])?;
            db.persist(PersistMode::SyncAll)?;
        }
        let before = dump(dir.path())?;

        let refused = |stage: &dyn Fn(&mut SpaceGroup) -> Result<()>, on_validated: Result<()>| -> Result<String> {
            let validated = std::cell::Cell::new(false);
            let opened = Database::open_staged(
                config(dir.path()),
                |init| stage(&mut init.group("test")),
                || {
                    validated.set(true);
                    on_validated
                },
            );
            let error = format!("{:#}", opened.err().expect("the open is refused"));
            assert_eq!(dump(dir.path())?, before, "{error}");
            assert_eq!(validated.get(), error == "not sound", "a refusal comes before `on_validated`: {error}");
            Ok(error)
        };
        let error = refused(
            &|group| changed(group, |group| RkyvSpace::<u32, u64>::stage(group, "notes", Placement::Shared).map(drop)),
            Ok(()),
        )?;
        assert!(error.starts_with("`test/notes` is stored as `StoreSpace<u32, Slice>`"), "{error}");
        let error = refused(&|group| changed(group, |_| Ok(())), Ok(()))?;
        assert!(error.starts_with("`test/notes` is stored but not declared"), "{error}");
        let error = refused(
            &|group| changed(group, |group| Notes::stage(group, "notes", Placement::Shared).map(drop)),
            Err(anyhow::anyhow!("not sound")),
        )?;
        assert_eq!(error, "not sound");

        // The same open, let through, writes all of it
        let db = open_with(config(dir.path()), |group| {
            changed(group, |group| Notes::stage(group, "notes", Placement::Shared).map(drop))
        })?;
        let meta = Meta::load(db.fjall())?;
        assert_eq!(meta.entry("test/drafts").map(|entry| entry.tree.as_str()), Some("shared"));
        assert_eq!((meta.entry("test/index").map(|entry| entry.id), meta.entry("test/cache")), (Some(8), None));
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "`cache` took the rebuild it was owed with it");
        drop((meta, db));
        let after = dump(dir.path())?;
        assert!(after.contains_key("space#7") && !after.contains_key("space#1"), "`new` has its tree, `drafts` moved");
        assert!(!after.contains_key("space#6"), "`cache` was dropped");
        let in_shared = |id: u8| after["shared"].iter().any(|(key, _)| key.starts_with(&[0, id]));
        assert!(!in_shared(4), "the interrupted upload was swept");
        assert!(!in_shared(5), "`index` was emptied");
        Ok(())
    }

    #[test]
    fn a_fresh_store_whose_open_is_refused_is_left_empty() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let opened = Database::open_staged(
            config(dir.path()),
            |init| as_written(&mut init.group("test")),
            || Err(anyhow::anyhow!("not sound")),
        );
        assert!(opened.is_err());
        assert!(dump(dir.path())?.is_empty(), "nothing, not even `meta`, was created");
        Ok(())
    }

    #[test]
    fn an_entry_belongs_to_the_space_before_its_first_dot_past_the_namespace() {
        assert_eq!(super::space_of("ns/notes"), "ns/notes");
        assert_eq!(super::space_of("ns/files.blobs.manifests"), "ns/files");
        assert_eq!(super::space_of("a.b/notes"), "a.b/notes");
        assert_eq!(super::space_of("a.b/search.postings"), "a.b/search");
    }

    #[test]
    fn a_type_changed_under_the_same_name_is_refused_as_changed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        drop(open_with(config(dir.path()), |group| {
            RkyvSpace::<u32, original::Note>::stage(group, "notes", Placement::Shared)
        })?);
        let opened =
            open_with(config(dir.path()), |group| RkyvSpace::<u32, edited::Note>::stage(group, "notes", Placement::Shared));
        let error = format!("{:#}", opened.err().expect("the open fails"));
        assert_eq!(
            error,
            "`test/notes` is stored as `RkyvSpace<u32, Note>`, which has changed since. Add a migration that changes it."
        );
        Ok(())
    }

    /// `test/index`, a `Notes` space rebuilt by `derivation`
    fn index(derivation: &'static str) -> impl Fn(&mut SpaceGroup) -> Result<Notes> {
        move |group| group.stage::<Notes, _>("index", Placement::Shared, Some(derivation))
    }

    /// Starts every rebuild `db` owes, as an app does
    fn start_rebuilds<S>(db: &Database<S>) -> Result<()> {
        let mut tx = db.write_tx()?;
        for derivation in db.pending_rebuilds()? {
            db.clear_pending_rebuild(&mut tx, &derivation);
        }
        tx.commit()??;
        Ok(())
    }

    #[test]
    fn a_derived_space_stored_as_another_type_is_emptied_under_a_fresh_id() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), index("IndexV1"))?;
            assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "a new derived space is built");
            fill(&db, &db, 3)?;
            start_rebuilds(&db)?;
            assert!(db.pending_rebuilds()?.is_empty());
        }
        let db = open_with(config(dir.path()), |group| {
            group.stage::<RkyvSpace<u32, u64>, _>("index", Placement::Shared, Some("IndexV1"))
        })?;
        assert_eq!((db.raw().id(), db.len(&NoTx)?), (1, 0));
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        assert_eq!(ids(db.fjall())?, [], "the rows stored as the old type are freed");
        Ok(())
    }

    #[test]
    fn a_derived_space_no_longer_declared_is_dropped_with_the_rebuild_it_was_owed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), |group| {
                let notes = Notes::stage(group, "notes", Placement::Shared)?;
                Ok((notes, group.stage::<Notes, _>("index", dedicated(), Some("IndexV1"))?))
            })?;
            fill(&db, &db.1, 3)?;
        }
        // The rebuild never started, and its derivation went with the space
        let db = open_with(config(dir.path()), |group| Notes::stage(group, "notes", Placement::Shared))?;
        assert!(Meta::load(db.fjall())?.entry("test/index").is_none());
        assert_eq!(trees(db.fjall()), ["shared"]);
        assert!(db.pending_rebuilds()?.is_empty());

        // Declared again, it starts empty and is built again
        drop(db);
        let db = open_with(config(dir.path()), |group| {
            let notes = Notes::stage(group, "notes", Placement::Shared)?;
            Ok((notes, group.stage::<Notes, _>("index", dedicated(), Some("IndexV1"))?))
        })?;
        assert_filled(&db.1, 0)?;
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        Ok(())
    }

    #[test]
    fn a_rebuild_stays_owed_while_a_space_still_names_its_derivation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        drop(open_with(config(dir.path()), |group| {
            let other = group.stage::<Notes, _>("other", Placement::Shared, Some("IndexV1"))?;
            Ok((index("IndexV1")(group)?, other))
        })?);
        let db = open_with(config(dir.path()), index("IndexV1"))?;
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "`index` still waits for it");
        Ok(())
    }

    #[test]
    fn a_changed_derivation_only_updates_the_entry() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), index("IndexV1"))?;
            fill(&db, &db, 3)?;
        }
        // Renamed before the rebuild started, which the new derivation's own fingerprint brings about instead
        let db = open_with(config(dir.path()), index("IndexV2"))?;
        assert_filled(&db, 3)?;
        let meta = Meta::load(db.fjall())?;
        let entry = meta.entry("test/index").expect("the space is recorded");
        assert_eq!((entry.id, entry.derived_by.as_deref()), (0, Some("IndexV2")));
        assert!(db.pending_rebuilds()?.is_empty(), "the old derivation's rebuild went with its name");
        Ok(())
    }

    #[test]
    fn a_plain_space_turned_derived_keeps_its_rows_and_owes_its_rebuild() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), |group| Notes::stage(group, "index", Placement::Shared))?;
            fill(&db, &db, 3)?;
        }
        let db = open_with(config(dir.path()), index("IndexV1"))?;
        assert_filled(&db, 3)?;
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "other code wrote its rows");
        drop(db);
        let db = open_with(config(dir.path()), |group| Notes::stage(group, "index", Placement::Shared))?;
        assert_eq!(Meta::load(db.fjall())?.entry("test/index").and_then(|entry| entry.derived_by.clone()), None);
        Ok(())
    }

    #[test]
    fn an_emptied_space_owes_its_rebuild_until_the_app_starts_it_whatever_dies_first() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), index("IndexV1"))?;
            fill(&db, &db, 3)?;
            start_rebuilds(&db)?;
        }
        let reindexed = || {
            open_with(config(dir.path()), |group| {
                group.stage::<RkyvSpace<u32, u64>, _>("index", Placement::Shared, Some("IndexV1"))
            })
        };
        // The open dies once the space is emptied, before it's handed to the app
        crash(Step::Unrecorded, reindexed);
        {
            let db = plain(dir.path())?;
            let meta = db.keyspace(crate::meta::META_KEYSPACE, KeyspaceCreateOptions::default)?;
            assert_eq!(crate::meta::pending_rebuilds(&NoTx, &db, &meta)?, ["IndexV1"]);
        }
        // Then the app dies before it starts the rebuild
        drop(reindexed()?);

        let db = reindexed()?;
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
        assert!(db.is_empty(&NoTx)?);
        start_rebuilds(&db)?;
        drop(db);
        assert!(reindexed()?.pending_rebuilds()?.is_empty(), "the rebuild started, so it's owed no more");
        Ok(())
    }

    #[test]
    fn a_derived_space_declared_plain_as_another_type_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        drop(open_with(config(dir.path()), index("IndexV1"))?);
        let opened = open_with(config(dir.path()), |group| RkyvSpace::<u32, u64>::stage(group, "index", Placement::Shared));
        assert_eq!(
            format!("{:#}", opened.err().expect("the open is refused")),
            "`test/index` is stored as `StoreSpace<u32, Slice>`, rebuilt by `IndexV1`, but declared as `RkyvSpace<u32, \
             u64>`, which nothing rebuilds. Declare it with `derived_by` again, or under a name of its own."
        );
        Ok(())
    }

    #[test]
    fn each_space_records_its_type() -> Result<()> {
        let dir = filled(Placement::Shared)?;
        let db = open(dir.path(), Placement::Shared)?;
        let meta = Meta::load(db.fjall())?;
        let entry = meta.entry("test/notes").expect("the space is recorded");
        assert_eq!(
            (entry.id, entry.tree.as_str(), entry.hash, entry.type_name.as_str(), entry.derived_by.as_deref()),
            (0, "shared", Notes::HASH, "StoreSpace<u32, Slice>", None)
        );
        Ok(())
    }

    #[test]
    fn a_move_out_of_shared_counts_only_its_own_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let db = open_with(config(dir.path()), |group| {
                Ok((Notes::stage(group, "big", Placement::Shared)?, Notes::stage(group, "small", Placement::Shared)?))
            })?;
            fill(&db, &db.0, ROWS)?;
            fill(&db, &db.1, 10)?;
        }
        let db = plain(dir.path())?;
        let shared = db.keyspace("shared", KeyspaceCreateOptions::default)?;
        shared.inner().rotate_memtable_and_wait()?;
        let layout = super::Layout::open(&db, dir.path(), 1024 * 1024)?;
        let location = |space: &str| layout.meta.entry(space).expect("the space is recorded").location();
        let size = |spaces: &[&str]| -> Result<u64> {
            let locations: Vec<_> = spaces.iter().map(|space| location(space)).collect();
            Ok(layout.size_of(&locations)? - db.inner().write_buffer_size())
        };
        let whole = shared.inner().disk_space();
        let (small, big) = (size(&["test/small"])?, size(&["test/big"])?);
        assert!(small < whole / 100, "{small} of {whole}");
        assert!(big > whole * 99 / 100, "{big} of {whole}");
        assert_eq!(size(&["test/small", "test/big"])?, small + big, "the memtables count once");
        Ok(())
    }

    #[test]
    fn a_new_space_starts_empty_under_an_id_no_entry_has_had() -> Result<()> {
        let dir = tempfile::tempdir()?;
        drop(open(dir.path(), Placement::Shared)?);
        {
            // An entry ahead of the counter, and rows under the id after it, which no space has had
            let db = plain(dir.path())?;
            let meta = db.keyspace(crate::meta::META_KEYSPACE, KeyspaceCreateOptions::default)?;
            let ghost = SpaceEntry::new(
                Location {
                    tree: "shared".to_owned(),
                    id: 5,
                },
                &Declared::of::<Notes>(),
            );
            meta.inner().insert("space/test/ghost", easy_rkyv::Rkyv::serialize(&ghost)?)?;
            let shared = db.keyspace("shared", KeyspaceCreateOptions::default)?;
            shared.inner().insert([0, 6, 0, 0, 0, 1], [1])?;
            db.persist(PersistMode::SyncAll)?;
        }
        let db = open_with(config(dir.path()), |group| {
            let notes = Notes::stage(group, "notes", Placement::Shared)?;
            let ghost = Notes::stage(group, "ghost", Placement::Shared)?;
            Ok((notes, ghost, Notes::stage(group, "new", Placement::Shared)?))
        })?;
        let new = &db.2;
        assert_eq!(new.raw().scope(), [0, 6]);
        assert_filled(new, 0)?;
        Ok(())
    }

    #[test]
    fn whole_space_reads_stay_in_the_space() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_with(config(dir.path()), |group| {
            Ok((Notes::stage(group, "a", Placement::Shared)?, Notes::stage(group, "b", Placement::Shared)?))
        })?;
        let (a, b) = &*db;
        let mut tx = db.write_tx()?;
        for number in [1, 2] {
            a.insert(&mut tx, number, Slice::from(&b"a"[..]))?;
            b.insert(&mut tx, number + 10, Slice::from(&b"b"[..]))?;
        }
        tx.commit()??;

        let keys: Vec<u32> = a.iter_keys(&NoTx).map(|key| key.map(|key| key.get())).collect::<Result<_>>()?;
        assert_eq!(keys, [1, 2]);
        assert_eq!(a.len(&NoTx)?, 2);
        assert_eq!(a.first_key_value(&NoTx).map(|row| row.key().map(|key| key.get())).transpose()?, Some(1));
        assert_eq!(a.last_key_value(&NoTx).map(|row| row.key().map(|key| key.get())).transpose()?, Some(2));
        assert_eq!(b.first_key_value(&NoTx).map(|row| row.key().map(|key| key.get())).transpose()?, Some(11));
        Ok(())
    }

    fn backed_up(dir: &Path, backups: &Path) -> DatabaseConfig {
        let settings = BackupSettings::new(backups.to_owned(), 4, 0);
        settings.set_enabled(false);
        config(dir).backup(&settings)
    }

    #[test]
    fn a_backup_recreates_each_tree_with_its_settings() -> Result<()> {
        let (dir, backups, work) = (tempfile::tempdir()?, tempfile::tempdir()?, tempfile::tempdir()?);
        // `shared` keeps large values apart, and a dedicated tree doesn't unless it asks to
        let plain_tree: Placement = Dedicated::new(1024 * 1024).into();
        let db = open_with(backed_up(dir.path(), backups.path()), |group| {
            Ok([Notes::stage(group, "notes", Placement::Shared)?, Notes::stage(group, "plain", plain_tree.clone())?])
        })?;
        for space in db.iter() {
            fill(&db, space, 3)?;
        }
        let (staging, archive) = (work.path().join("staging"), work.path().join("archive"));
        std::fs::create_dir_all(&staging)?;
        std::fs::create_dir_all(&archive)?;
        let name = db.create_backup(&staging, &archive, &BackupProgress::default())?;
        drop(db);

        let restored = tempfile::tempdir()?;
        let archive = std::fs::File::open(backups.path().join(name))?;
        tar::Archive::new(zstd::stream::read::Decoder::new(archive)?).unpack(restored.path())?;
        {
            let db = plain(restored.path())?;
            let separated = |tree: &str| -> Result<bool> {
                let keyspace = db.keyspace(tree, KeyspaceCreateOptions::default)?;
                Ok(keyspace.inner().is_kv_separated())
            };
            assert_eq!((separated("shared")?, separated("space#1")?), (true, false));
        }
        let db = open_with(config(restored.path()), |group| {
            Ok([Notes::stage(group, "notes", Placement::Shared)?, Notes::stage(group, "plain", plain_tree.clone())?])
        })?;
        for space in db.iter() {
            assert_filled(space, 3)?;
        }
        Ok(())
    }
}
