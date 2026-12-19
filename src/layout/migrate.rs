//! Running one migration. It reads only its old spaces, frozen while it runs, and builds each new space under a fresh
//! id that nothing can read until the commit, a single meta write, points the space's entry at it. So a crash or a
//! failure at any point leaves the store exactly at the migration before, and the migration reruns from scratch: the
//! next open throws its targets away and hands their ids back ([`clean_up_migration`](Layout::clean_up_migration)).

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};
use bytesize::ByteSize;
use fjall::{Guard, OptimisticTxDatabase, OptimisticTxKeyspace, PersistMode, Slice};
use log::info;

use super::{Layout, Progress, check_room, space_of};
use crate::batch::{BatchWriter, MIGRATION_BATCH_BYTES, advance, read_batch, remove_range};
use crate::build::{OldSpaces, Target, TargetRule, TargetSource};
use crate::crash::{CrashPoint, reached};
use crate::held_blob_space::renamed_part;
use crate::meta::{LastMigration, Location, MigrationInProgress, SHARED_TREE, SpaceEntry};
use crate::migration::{Migration, MigrationDecl, OpDecl, OpKind};
use crate::placement::{Dedicated, Placement};
use crate::prefix::prefix_bounds;
use crate::space::{RawSpace, ensure_storable};
use crate::{NoTx, Readable, shown_bytes};

#[cfg(test)]
mod tests;

/// What an open does with one listed migration, whatever its type: checks what it describes, and runs it
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct MigrationRunner {
    /// Describes its targets with every old space read as empty, and checks the descriptions
    pub(crate) check: fn(&OptimisticTxDatabase) -> Result<()>,
    pub(crate) run: fn(&mut Layout, &Run<'_>) -> Result<()>,
}

/// The [`MigrationRunner`] of `M`, which `#[derive(Schema)]` lists for each of its migrations
#[doc(hidden)]
pub const fn runner<M: Migration>() -> MigrationRunner {
    MigrationRunner {
        check: check_migration::<M>,
        run: Layout::run_migration::<M>,
    }
}

/// Describes `M`'s targets with every old space read as empty, as before anything is written, when a later migration's
/// old spaces may not exist yet, and checks the descriptions. Descriptions read no rows, so it costs nothing.
fn check_migration<M: Migration>(database: &OptimisticTxDatabase) -> Result<()> {
    let old = M::freeze(&OldSpaces::new(database, HashMap::new()));
    check_described(&M::DECLARATION, &M::targets(&old, M::build(&old)))
}

/// A migration to run, and where it stands
pub(crate) struct Run<'p> {
    /// Its identity in the history, which the store records once it commits
    pub(crate) identity: u128,
    /// Its place among the migrations this open runs, from 1, and how many those are
    pub(crate) place: (usize, usize),
    /// Where the schema puts a full name, or `None` for one it doesn't declare, which is built in `shared`
    pub(crate) placement: &'p dyn Fn(&str) -> Option<Placement>,
}

/// Where a target is built: its fresh id in its tree, and the settings its tree is created with
struct Reserved {
    location: Location,
    settings: Dedicated,
}

/// What the commit does to the entries the store had before the migration
#[derive(Default)]
struct Replaced {
    /// The entries that go: the old side of each change, removal and discard, and any empty space in a target's way
    dropped: Vec<(String, SpaceEntry)>,
    /// The entries that move, each from its name to a new one, keeping the id and tree their rows are under
    renamed: Vec<(String, String, SpaceEntry)>,
}

/// A target as one pass over its sources builds it
struct Output<'t, 'a> {
    target: &'t Target<'a>,
    keyspace: OptimisticTxKeyspace,
    /// What its keys start with in its tree
    scope: Vec<u8>,
    /// The rows its sources handed it, and the rows it holds
    read: u64,
    rows: u64,
}

impl Layout {
    /// Runs the migration `M` as `run` says: checks the store has what it declares, describes every target and checks
    /// the descriptions, checks there's room, reserves the targets, builds them, commits, and frees what they replaced
    pub(crate) fn run_migration<M: Migration>(&mut self, run: &Run<'_>) -> Result<()> {
        let migration = &M::DECLARATION;
        ensure!(
            self.meta.in_progress().is_none(),
            "Migration `{}` can't run while another's targets are still to be thrown away",
            migration.name
        );
        let replaced = self.check_before(migration)?;
        let old = M::freeze(&self.old_spaces(migration)?);
        let targets = M::targets(&old, M::build(&old));
        check_described(migration, &targets)?;
        let (place, pending) = run.place;
        info!("Running migration `{}` ({place} of {pending}), which {}", migration.name, described(migration, &targets));
        reached(CrashPoint::Described)?;

        self.check_room_for(migration, &targets)?;
        let reserved = self.reserve(run, &targets)?;
        self.build_targets(migration, &targets, &reserved)?;
        reached(CrashPoint::Built)?;
        self.commit_migration(migration, run, &targets, &reserved, &replaced)?;
        for (_, entry) in &replaced.dropped {
            if entry.tree != SHARED_TREE {
                self.drop_tree(&entry.tree)?;
            }
        }
        info!("Ran migration `{}`", migration.name);
        reached(CrashPoint::MigrationFreed)
    }

    /// Throws away a migration that reserved its targets and didn't commit: each target's tree is dropped and its rows
    /// in `shared` removed, then one synced write deletes the record and hands the ids back. A crash anywhere in this
    /// repeats it on the next open, since the record goes last.
    pub(crate) fn clean_up_migration(&mut self) -> Result<()> {
        let Some(in_progress) = self.meta.in_progress().cloned() else {
            return Ok(());
        };
        info!("Throwing away the targets of a migration that didn't commit, so it runs again from scratch");
        for (id, tree) in &in_progress.ids {
            if tree != SHARED_TREE {
                self.drop_tree(tree)?;
            } else if let Some(shared) = self.existing(SHARED_TREE)? {
                remove_range(&self.database, &shared, prefix_bounds(id.to_be_bytes().to_vec()))?;
            }
        }
        reached(CrashPoint::Emptying)?;
        self.database.persist(PersistMode::SyncAll)?;
        reached(CrashPoint::Emptied)?;
        let mut writer = self.meta_writer();
        for (_, tree) in &in_progress.ids {
            if self.meta.settings(tree).is_some() && tree != SHARED_TREE {
                self.meta.forget_tree(&mut writer, tree);
            }
        }
        self.meta.abandon_migration(&mut writer);
        self.commit_meta(writer)?;
        reached(CrashPoint::CleanedUp)
    }

    /// Checks every space the migration names against the store, and works out what its commit replaces. A space it
    /// reads, changes, removes, discards or renames has to be stored as the type it declares, or not at all, when it
    /// reads as empty: a space no migration adds is only created by staging, so a store that skipped the release that
    /// declared it has no entry for it yet. A space it adds or renames onto can only be taken by an empty one, which a
    /// dev build created before the migration was written, and which the commit replaces.
    fn check_before(&self, migration: &MigrationDecl) -> Result<Replaced> {
        let mut replaced = Replaced::default();
        for op in migration.ops {
            let Some(old_type) = op.old_type else {
                replaced.dropped.extend(self.in_the_way(migration, op, op.space)?);
                continue;
            };
            let entries = self.entries_of(op.space);
            if let Some((_, entry)) = entries.iter().find(|(_, entry)| entry.hash != old_type.hash) {
                bail!(
                    "migration `{}`, field `{}`: its old type is `{}`, but the store has `{}` as `{}`",
                    migration.name,
                    op.field,
                    old_type.type_text,
                    op.space,
                    entry.type_name
                );
            }
            match op.kind {
                OpKind::Change | OpKind::Remove | OpKind::Discard => replaced.dropped.extend(entries),
                OpKind::Rename => {
                    let to = op.to.unwrap_or(op.space);
                    if to != op.space {
                        replaced.dropped.extend(self.in_the_way(migration, op, to)?);
                    }
                    self.rename_parts(migration, op, to, entries, &mut replaced)?;
                }
                OpKind::Read | OpKind::Add => {}
            }
        }
        Ok(replaced)
    }

    /// The entries of the space `space`, its parts' included, each with its name
    fn entries_of(&self, space: &str) -> Vec<(String, SpaceEntry)> {
        self.meta
            .spaces()
            .filter(|(name, _)| space_of(name) == space)
            .map(|(name, entry)| (name.to_owned(), entry.clone()))
            .collect()
    }

    /// Works out where `entries`, the space `op` renames and its parts, go: under `to`, a held blob space's variants
    /// renamed as `op` says. Each keeps its id and tree, so only its entry moves and no row is copied, blobs included. A
    /// variant the store has under a name another is renamed to is in the way: dropped when it's empty, and refused
    /// when it holds rows.
    fn rename_parts(
        &self,
        migration: &MigrationDecl,
        op: &OpDecl,
        to: &str,
        entries: Vec<(String, SpaceEntry)>,
        replaced: &mut Replaced,
    ) -> Result<()> {
        // Each part, the name it takes, and whether that's under its variant's new name
        let parts: Vec<(String, String, bool, SpaceEntry)> = entries
            .into_iter()
            .map(|(name, entry)| {
                let part = &name[op.space.len()..];
                let renamed = renamed_part(part, op.variants);
                let onto = format!("{to}{}", renamed.as_deref().unwrap_or(part));
                (name, onto, renamed.is_some(), entry)
            })
            .collect();
        let taken: HashSet<String> =
            parts.iter().filter(|(_, _, renamed, _)| *renamed).map(|(_, onto, ..)| onto.clone()).collect();
        for (name, onto, renamed, entry) in parts {
            if !renamed && taken.contains(&onto) {
                if self.holds_rows(&entry.location())? {
                    bail!(variant_squatter_refusal(migration, op, &name[op.space.len()..]));
                }
                replaced.dropped.push((name, entry));
            } else if name != onto {
                replaced.renamed.push((name, onto, entry));
            }
        }
        Ok(())
    }

    /// The entries in the way of `op`'s target `name`, none of which may hold rows
    fn in_the_way(&self, migration: &MigrationDecl, op: &OpDecl, name: &str) -> Result<Vec<(String, SpaceEntry)>> {
        let entries = self.entries_of(name);
        for (_, entry) in &entries {
            if self.holds_rows(&entry.location())? {
                bail!(squatter_refusal(migration, op, name, entry));
            }
        }
        Ok(entries)
    }

    pub(super) fn holds_rows(&self, location: &Location) -> fjall::Result<bool> {
        let Some(tree) = self.existing(&location.tree)? else {
            return Ok(false);
        };
        let first = Readable::prefix(&NoTx, &self.database, &tree, location.scope()).next();
        Ok(first.map(Guard::key).transpose()?.is_some())
    }

    /// The migration's old spaces as the store has them, each bound to its tree. A space whose tree doesn't exist has no
    /// rows, so it reads as empty like one with no entry, and nothing is created before the targets are reserved.
    fn old_spaces(&self, migration: &MigrationDecl) -> Result<OldSpaces> {
        let mut spaces = HashMap::new();
        for op in migration.ops.iter().filter(|op| op.old_type.is_some()) {
            let Some(entry) = self.meta.entry(op.space) else {
                continue;
            };
            let Some(tree) = self.existing(&entry.tree)? else {
                continue;
            };
            let raw = RawSpace::new(self.database.clone(), op.space, &entry.location());
            raw.bind(tree);
            spaces.insert(op.space, raw);
        }
        Ok(OldSpaces::new(&self.database, spaces))
    }

    /// Fails unless the store has room for a copy of every source the targets read, each counted once however many
    /// read it, since a split's targets add up to about one copy of their source
    fn check_room_for(&self, migration: &MigrationDecl, targets: &[Target<'_>]) -> Result<()> {
        let sources: BTreeSet<&str> =
            targets.iter().flat_map(|target| target.sources.iter().filter_map(TargetSource::name)).collect();
        let size = self.size_of(&self.locations(sources.iter().copied()))?;
        check_room(&self.path, size, |needed, free| {
            format!(
                "Migration `{}` needs {needed} free to copy the {} its targets read, but `{}` has {free}. Free some disk \
                 space.",
                migration.name,
                ByteSize(size),
                self.path.display()
            )
        })
    }

    /// Where each of the spaces `names` the store has lives
    fn locations<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Vec<Location> {
        names.into_iter().filter_map(|name| self.meta.entry(name)).map(SpaceEntry::location).collect()
    }

    /// Takes a fresh id for each target, placed as the schema places its name, and records them with the migration in
    /// one synced write before anything is created under them. So a crash can never leave a tree no record names while
    /// its id is handed out again. Only then does each target get a clean place: a tree of its own, or its id's range
    /// in `shared`.
    fn reserve(&mut self, run: &Run<'_>, targets: &[Target<'_>]) -> Result<Vec<Reserved>> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut reserved = Vec::with_capacity(targets.len());
        for target in targets {
            let id = self.meta.new_id()?;
            let (tree, settings) = self.wanted(&(run.placement)(target.space).unwrap_or_default(), id);
            reserved.push(Reserved {
                location: Location {
                    tree,
                    id,
                },
                settings,
            });
        }
        let mut writer = self.meta_writer();
        let in_progress = MigrationInProgress {
            identity: run.identity,
            ids: reserved.iter().map(|reserved| (reserved.location.id, reserved.location.tree.clone())).collect(),
        };
        self.meta.begin_migration(&mut writer, in_progress)?;
        self.meta.record_next_id(&mut writer);
        writer.commit()?;
        reached(CrashPoint::Reserving)?;
        self.database.persist(PersistMode::SyncAll)?;
        reached(CrashPoint::Reserved)?;

        for (target, reserved) in targets.iter().zip(&reserved) {
            let Location {
                tree,
                id,
            } = &reserved.location;
            if tree == SHARED_TREE {
                self.record_shared()?;
                let shared = self.tree(SHARED_TREE, &reserved.settings, target.space)?;
                remove_range(&self.database, &shared, prefix_bounds(id.to_be_bytes().to_vec()))?;
            } else {
                self.drop_tree(tree)?;
                let keyspace = self.database.keyspace(tree, || reserved.settings.create_options())?;
                self.trees.insert(tree.clone(), keyspace);
            }
        }
        Ok(reserved)
    }

    /// Builds every target. Targets whose builders read exactly the same sources, like each target of a split, are
    /// built together in one pass, which hands each row to every one of them. Fixed rows are a source of their own, so a
    /// target with them is built in a pass of its own.
    fn build_targets(&self, migration: &MigrationDecl, targets: &[Target<'_>], reserved: &[Reserved]) -> Result<()> {
        let mut groups: Vec<(Vec<Grouped>, Vec<Output<'_, '_>>)> = Vec::new();
        for (index, (target, reserved)) in targets.iter().zip(reserved).enumerate() {
            let output = Output {
                target,
                keyspace: self.trees.get(&reserved.location.tree).cloned().expect("reserving opened every target's tree"),
                scope: reserved.location.scope(),
                read: 0,
                rows: 0,
            };
            let sources: Vec<Grouped> = target
                .sources
                .iter()
                .map(|source| source.name().map_or(Grouped::FixedRowsOf(index), Grouped::Space))
                .collect();
            match groups.iter_mut().find(|(group, _)| *group == sources) {
                Some((_, outputs)) => outputs.push(output),
                None => groups.push((sources, vec![output])),
            }
        }
        for (_, mut outputs) in groups {
            self.build_group(migration, &mut outputs)?;
        }
        Ok(())
    }

    /// Builds `outputs` in one pass over the sources they share, which each of their builders reads in this order:
    /// every row is read once and handed to each builder, and one writer writes what they make
    fn build_group(&self, migration: &MigrationDecl, outputs: &mut [Output<'_, '_>]) -> Result<()> {
        let first = outputs[0].target;
        let sources = &first.sources;
        let names = listed(outputs.iter().map(|output| output.target.space)).unwrap_or_default();
        let from = joined(sources.iter().map(TargetSource::shown));
        // Fixed rows are only ever in memory, so only a pass that scans counts what's on disk and what's read
        let scans = sources.iter().any(|source| source.name().is_some());
        let size = self.size_of(&self.locations(sources.iter().filter_map(TargetSource::name)))?;
        let on_disk = if scans {
            format!(" ({} on disk)", ByteSize(size))
        } else {
            String::new()
        };
        match &from {
            Some(from) => info!("Building {names} from {from}{on_disk}"),
            None => info!("Building {names} empty"),
        }
        let mut progress = Progress::new(format!("Building {names}"), "read", size);
        let mut writer = BatchWriter::new(&self.database, MIGRATION_BATCH_BYTES);
        for (position, source) in sources.iter().enumerate() {
            match source {
                TargetSource::Scanned {
                    name,
                    space,
                    ..
                } => {
                    if space.is_absent() {
                        continue;
                    }
                    let (keyspace, scope) = (space.keyspace(), space.scope());
                    let mut range = prefix_bounds(scope.to_vec());
                    loop {
                        let batch =
                            read_batch(&self.database.read_tx(), &self.database, keyspace, &range, MIGRATION_BATCH_BYTES)?;
                        let Some(last) = batch.last().map(|(key, _)| key.clone()) else {
                            break;
                        };
                        for (key, value) in batch {
                            #[cfg(feature = "testkit")]
                            crate::testkit::probe::scanned(name);
                            progress.add(key.len() + value.len());
                            let body = &key[scope.len()..];
                            for output in outputs.iter_mut() {
                                output.take(&mut writer, position, body, value.clone()).with_context(|| {
                                    format!(
                                        "migration `{}`, building `{}` from `{name}`, at the key {}",
                                        migration.name,
                                        output.target.space,
                                        shown_bytes(body)
                                    )
                                })?;
                            }
                            if writer.checkpoint()? {
                                reached(CrashPoint::Building)?;
                            }
                        }
                        if !advance(&self.database.read_tx(), &self.database, keyspace, &mut range, &last)? {
                            break;
                        }
                        progress.log();
                    }
                }
                TargetSource::Fixed(rows) => {
                    let [output] = &mut *outputs else {
                        unreachable!("a target with fixed rows is built in a pass of its own")
                    };
                    let space = output.target.space;
                    // A key type whose `Ord` tells apart keys that encode alike would let one row overwrite another
                    let mut keys = HashSet::new();
                    rows(&mut |key, value| {
                        ensure!(keys.insert(key.clone()), "two fixed rows have keys that encode alike, as {}", shown_bytes(&key));
                        output.put(&mut writer, key, value)?;
                        if writer.checkpoint()? {
                            reached(CrashPoint::Building)?;
                        }
                        Ok(())
                    })
                    .with_context(|| format!("migration `{}`, building `{space}` from fixed rows", migration.name))?;
                }
            }
        }
        writer.commit()?;
        for output in outputs.iter() {
            let (space, rows) = (output.target.space, thousands(output.rows));
            let read = if scans {
                format!(" ({} read)", thousands(output.read))
            } else {
                String::new()
            };
            match &from {
                Some(from) => info!("`{space}`: {rows} rows from {from}{read}"),
                None => info!("`{space}`: empty"),
            }
        }
        Ok(())
    }

    /// Commits the migration in one meta write: every target's entry points at its fresh id, removed and discarded
    /// entries go, renamed ones move, and the store's last migration becomes this one, which ends the one in progress.
    /// It's synced before anything it replaced is freed.
    fn commit_migration(
        &mut self,
        migration: &MigrationDecl,
        run: &Run<'_>,
        targets: &[Target<'_>],
        reserved: &[Reserved],
        replaced: &Replaced,
    ) -> Result<()> {
        let mut writer = self.meta_writer();
        let mut placed = BTreeSet::new();
        for (target, reserved) in targets.iter().zip(reserved) {
            if reserved.location.tree != SHARED_TREE {
                self.meta.record_tree(&mut writer, &reserved.location.tree, &reserved.settings)?;
            }
            self.meta.place(&mut writer, target.space, SpaceEntry::new(reserved.location.clone(), &target.declared))?;
            placed.insert(target.space);
        }
        for (_, to, entry) in &replaced.renamed {
            self.meta.place(&mut writer, to, entry.clone())?;
            placed.insert(to.as_str());
        }
        let gone = replaced.dropped.iter().map(|(name, _)| name).chain(replaced.renamed.iter().map(|(name, ..)| name));
        for name in gone.filter(|name| !placed.contains(name.as_str())) {
            self.meta.forget(&mut writer, name);
        }
        for (_, entry) in &replaced.dropped {
            if entry.tree != SHARED_TREE {
                self.meta.forget_tree(&mut writer, &entry.tree);
            }
        }
        // An empty derived space in a target's way may have been the last to owe a rebuild
        self.meta.drop_unneeded_rebuilds(&mut writer);
        let last = LastMigration {
            identity: run.identity,
            name: migration.name.to_owned(),
            applied_at: jiff::Timestamp::now().as_millisecond(),
            count: self.meta.last_migration().map_or(0, |last| last.count) + 1,
        };
        self.meta.end_migration(&mut writer, last)?;
        self.meta.record_next_id(&mut writer);
        writer.commit()?;
        reached(CrashPoint::MigrationCommitted)?;
        self.database.persist(PersistMode::SyncAll)?;
        reached(CrashPoint::MigrationSynced)?;
        Ok(())
    }
}

impl Output<'_, '_> {
    /// Hands the row the old space at `position` has under `body` to the target's builder, and puts each row it makes
    fn take(&mut self, writer: &mut BatchWriter, position: usize, body: &[u8], value: Slice) -> Result<()> {
        let target = self.target;
        let TargetSource::Scanned {
            rows,
            ..
        } = &target.sources[position]
        else {
            unreachable!("targets built together scan the same old spaces in the same order")
        };
        self.read += 1;
        rows(body, value, &mut |key, value| self.put(writer, key, value))
    }

    /// Batches a row the target's builder made under `key`. A target with a collision rule reads every key first, from
    /// what the writer batched or what it committed.
    fn put(&mut self, writer: &mut BatchWriter, key: Slice, value: Slice) -> Result<()> {
        let target = self.target;
        let stored = Slice::from([&self.scope[..], &key[..]].concat());
        ensure_storable(&stored, target.space)?;
        let Some(rule) = &target.rule else {
            writer.insert(&self.keyspace, stored, value);
            self.rows += 1;
            return Ok(());
        };
        let there = match writer.batched(&self.keyspace, &stored) {
            Some(there) => Some(there.clone()),
            None => Readable::get(&NoTx, &self.keyspace, &stored)?,
        };
        let value = match (there, rule) {
            (None, _) => {
                self.rows += 1;
                value
            }
            (Some(_), TargetRule::Fail) => {
                bail!("`{}` already has the key {}, and its rule is `Collision::Fail`", target.space, shown_bytes(&key))
            }
            (Some(there), TargetRule::Merge(merge)) => merge(&key, there, value)?,
        };
        writer.put(&self.keyspace, stored, value);
        Ok(())
    }
}

/// A target's source as targets are grouped by it: an old space, which targets can share, or the fixed rows of the
/// target at an index, which are its own
#[derive(PartialEq)]
enum Grouped {
    Space(&'static str),
    FixedRowsOf(usize),
}

/// Checks the migration's descriptions against its declaration, which reads and writes nothing: no builder has two
/// collision rules, the rows of every space it removes and the old rows of every space it changes are taken over, and
/// `.consuming` only names a space whose rows go. Whether a space holds rows doesn't count, so a mistake shows the first
/// time the migration runs anywhere, on an empty store too.
fn check_described(migration: &MigrationDecl, targets: &[Target<'_>]) -> Result<()> {
    let name = migration.name;
    let mut refusals = Vec::new();
    for target in targets.iter().filter(|target| target.rules_nested) {
        refusals.push(format!(
            "migration `{name}` builds `{}` with a builder that has an `on_collision` of its own chained into another, \
             but one rule decides every collision. Give `on_collision` once, after the last `chain`.",
            target.space
        ));
    }
    for op in migration.ops {
        match op.kind {
            OpKind::Remove if !targets.iter().any(|target| target.takes(op.space)) => refusals.push(format!(
                "migration `{name}` removes `{}`, but no builder reads its rows. If a builder reads them by key, add \
                 `.consuming(&old.{})` to it. Use `Discard` if they're meant to be dropped.",
                op.space, op.field
            )),
            OpKind::Change if !targets.iter().any(|target| target.space == op.space && target.takes(op.space)) => {
                refusals.push(format!(
                    "migration `{name}` changes `{}`, but its builder doesn't read its old rows (it's `Build::empty()`, fixed \
                     rows or built from other spaces). Use `Discard` and declare it again if it's meant to start over.",
                    op.space
                ));
            }
            _ => {}
        }
    }
    let consumed: BTreeSet<&str> = targets.iter().flat_map(|target| target.consuming.iter().copied()).collect();
    for space in consumed {
        let does = match migration.op(space).map(|op| op.kind) {
            Some(OpKind::Read) => "only reads it",
            Some(OpKind::Discard) => "discards it, which drops its rows on purpose",
            Some(OpKind::Rename) => "renames it, which keeps its rows",
            _ => continue,
        };
        refusals
            .push(format!("`{name}` marks `{space}` as consumed, but {does}. Remove the `.consuming`, or `Remove` the space."));
    }
    match refusals.is_empty() {
        true => Ok(()),
        false => bail!(refusals.join("\n")),
    }
}

/// Why `op` of `migration` can't add or rename onto `name`, which the store already has as `entry`, with rows
pub(super) fn squatter_refusal(migration: &MigrationDecl, op: &OpDecl, name: &str, entry: &SpaceEntry) -> String {
    let does = match op.kind {
        OpKind::Rename => format!("renames `{}` to `{name}`", op.space),
        _ => format!("adds `{name}`"),
    };
    format!(
        "migration `{}` {does}, but the store already has a `{name}` with rows, stored as `{}`. Merging the two isn't \
         something to guess at, so empty that space or discard it in a migration before this one.",
        migration.name, entry.type_name
    )
}

/// What `migration` does, for its log line: the spaces it builds, and the ones and the variants it renames
fn described(migration: &MigrationDecl, targets: &[Target<'_>]) -> String {
    let mut does: Vec<String> =
        listed(targets.iter().map(|target| target.space)).map(|built| format!("builds {built}")).into_iter().collect();
    for op in migration.ops.iter().filter(|op| op.kind == OpKind::Rename) {
        if let Some(to) = op.to {
            does.push(format!("renames `{}` to `{to}`", op.space));
        }
        if let Some(variants) = joined(op.variants.iter().map(|(old, new)| format!("`{old}` to `{new}`"))) {
            does.push(format!("renames `{}`'s variants {variants}", op.space));
        }
    }
    joined(does).unwrap_or_else(|| "builds nothing".to_owned())
}

/// Why `op` of `migration` can't rename a variant onto the one `part` is a part of, which the store has with rows
fn variant_squatter_refusal(migration: &MigrationDecl, op: &OpDecl, part: &str) -> String {
    let variant = part.strip_prefix('.').and_then(|part| part.split_once('.')).map_or(part, |(variant, _)| variant);
    let old = op.variants.iter().find(|(_, new)| *new == variant).map_or(variant, |(old, _)| *old);
    format!(
        "migration `{}` renames the variant `{old}` of `{}` to `{variant}`, but the store already has a `{variant}` variant \
         of it with blobs. Merging the two isn't something to guess at, so rename `{old}` to a name the space doesn't have.",
        migration.name, op.space
    )
}

/// `names` in backticks, as "`a`", "`a` and `b`" or "`a`, `b` and `c`", or `None` when there are none
pub(super) fn listed<'n>(names: impl IntoIterator<Item = &'n str>) -> Option<String> {
    joined(names.into_iter().map(|name| format!("`{name}`")))
}

/// `items` as "a", "a and b" or "a, b and c", or `None` when there are none
fn joined(items: impl IntoIterator<Item = String>) -> Option<String> {
    let names: Vec<String> = items.into_iter().collect();
    match names.split_last()? {
        (last, []) => Some(last.clone()),
        (last, rest) => Some(format!("{} and {last}", rest.join(", "))),
    }
}

/// `number` with its thousands set apart, as "1,203"
fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut shown = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            shown.push(',');
        }
        shown.push(digit);
    }
    shown
}
