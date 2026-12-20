//! Where a store stands in the history its build lists, and what an open does about it before staging. It places the
//! store in the list by the identity of its last migration, checks it against the spaces it should hold there and every
//! pending migration's descriptions, all before anything is written. Then it creates a fresh store, throws away a
//! migration that didn't commit, backs the store up and runs the pending migrations.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use log::info;

use super::migrate::{MigrationRunner, Run, listed};
use super::{Expected, Layout};
use crate::BACKUP_SUFFIX;
use crate::crash::{CrashPoint, reached};
use crate::meta::{LastMigration, PreMigrationBackup};
use crate::migration::{Lock, MigrationDecl, OpDecl, OpKind};
use crate::placement::Placement;
use crate::schema::{GroupDecl, Schema};
use crate::space_type::short_type_name;

#[cfg(test)]
mod tests;

/// The history a build lists, as an open places a store in it and runs the rest
pub(crate) struct Listed {
    pub(crate) migrations: &'static [MigrationDecl],
    /// The spaces before the first migration, then after each one. Empty when the open has none to check the store
    /// against, as when a test stages spaces by hand.
    pub(crate) states: &'static [&'static [GroupDecl]],
    pub(crate) runners: &'static [MigrationRunner],
    /// Where the schema puts a full name, which is where a migration builds it
    pub(crate) placement: fn(&str) -> Option<Placement>,
    /// The schema's `after`, the newest migration pruned from the front of the list
    pub(crate) after: Option<u128>,
}

impl Listed {
    /// No migrations, and no states to check against
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) const NONE: Self = Self {
        migrations: &[],
        states: &[],
        runners: &[],
        placement: |_| None,
        after: None,
    };

    pub(crate) fn of<S: Schema>() -> Self {
        Self {
            migrations: S::MIGRATIONS,
            states: S::STATES,
            runners: S::RUNNERS,
            placement: S::placement,
            after: S::AFTER,
        }
    }

    /// Each listed migration's identity, in order
    fn identities(&self) -> Vec<u128> {
        let mut predecessor = self.after;
        self.migrations
            .iter()
            .map(|migration| {
                let identity = migration.identity(predecessor);
                predecessor = Some(identity);
                identity
            })
            .collect()
    }

    /// The identity of the migration the list starts after: the schema's `after`, or without one, the first listed
    /// migration's lock's `after`. None when it starts with the first migration ever written, or a draft.
    fn start(&self) -> Option<u128> {
        if self.after.is_some() {
            return self.after;
        }
        match self.migrations.first()?.lock {
            Lock::Locked {
                after,
                ..
            } => after,
            Lock::Unlocked => None,
        }
    }
}

/// Where an open found the store in its build's list
pub(crate) struct Startup {
    /// Whether the store is fresh, which starts at the end of the list
    fresh: bool,
    /// How many of the listed migrations the store has run, as the first so many. The rest are pending.
    ran: usize,
    identities: Vec<u128>,
    /// Whether a migration that didn't commit is still to be thrown away
    leftover: bool,
}

impl Startup {
    /// How many listed migrations the store hasn't run
    pub(crate) fn pending(&self) -> usize {
        self.identities.len() - self.ran
    }

    /// The listed migrations the store hasn't run, in order
    pub(crate) fn pending_of<'a>(&self, listed: &'a Listed) -> &'a [MigrationDecl] {
        &listed.migrations[self.ran..]
    }

    /// Whether the spaces can be staged and checked before anything is written. Nothing changes their entries until
    /// staging when no migration is pending. A migration left in progress is thrown away first even then, so the ids it
    /// hands back are the next ones staging takes.
    pub(crate) fn stages_first(&self) -> bool {
        self.pending() == 0 && !self.leftover
    }

    /// Refuses a store with migrations pending when the config asks for a backup before they run and there's no backup
    /// `directory` to put it in, which is a refusal like any other, so it comes before anything is written
    pub(crate) fn check_backup(&self, backs_up: bool, directory: &Path) -> Result<()> {
        ensure!(
            !backs_up || self.pending() == 0 || !directory.as_os_str().is_empty(),
            "{} pending, and the config asks for a backup before migrations run, but sets no backup path.",
            match self.pending() {
                1 => "A migration is".to_owned(),
                pending => format!("{pending} migrations are"),
            }
        );
        Ok(())
    }
}

impl Layout {
    /// Places the store in `listed` and checks it, reading only. A fresh store starts at the end of the list, and only
    /// has every listed migration's descriptions checked. Any other is placed by its last migration, checked against
    /// the spaces it should hold there, and has each pending migration's descriptions checked.
    pub(crate) fn validate(&self, listed: &Listed) -> Result<Startup> {
        let identities = listed.identities();
        if self.meta.is_fresh() {
            for runner in listed.runners {
                (runner.check)(&self.database)?;
            }
            return Ok(Startup {
                fresh: true,
                ran: identities.len(),
                identities,
                leftover: false,
            });
        }
        let ran = self.position(listed, &identities)?;
        if let Some(state) = listed.states.get(ran) {
            self.check_state(state, &listed.migrations[ran..])?;
        }
        for runner in &listed.runners[ran..] {
            (runner.check)(&self.database)?;
        }
        Ok(Startup {
            fresh: false,
            ran,
            identities,
            leftover: self.meta.in_progress().is_some(),
        })
    }

    /// How many of the listed migrations the store has run: up to the one its last migration is, or none when its last
    /// is the one the list starts after. Any other history disagrees with the list, which can't be repaired, since
    /// running it would apply migrations to a state they weren't written for.
    fn position(&self, listed: &Listed, identities: &[u128]) -> Result<usize> {
        let first = listed.migrations.first();
        let Some(last) = self.meta.last_migration() else {
            if listed.start().is_none() {
                return Ok(0);
            }
            let pruned = match first {
                Some(first) => format!("its first, `{}`, comes after one that was pruned", first.name),
                None => "the schema's `after` names the newest one pruned".to_owned(),
            };
            bail!(
                "This store has run no migrations, but this build's list starts after migrations it no longer has: \
                 {pruned}. The store is older than the oldest migration this build has, so open it with an older release \
                 first."
            );
        };
        if let Some(index) = identities.iter().position(|identity| *identity == last.identity) {
            return Ok(index + 1);
        }
        if listed.start() == Some(last.identity) {
            return Ok(0);
        }
        let Some(first) = first else {
            if listed.after.is_none() {
                bail!(
                    "This build lists no migrations, but the store has run {}. Prune with `migrateable prune`, which keeps \
                     where the list starts in the schema's `after`, or keep at least the newest migration.",
                    last.described()
                );
            }
            bail!(
                "This store's last migration is {}, which isn't the one this build's schema starts after, the newest one \
                 it pruned. The store is older than that (open it with an older release first), or it ran migrations \
                 this build doesn't have (a newer build or another branch).",
                last.described()
            );
        };
        let unlocked = |migration: &&MigrationDecl| migration.lock == Lock::Unlocked;
        if let Some(at) = listed.migrations.iter().position(|migration| unlocked(&migration) && migration.name == last.name) {
            // An unlocked migration's identity covers every one before it, so an edit to an earlier draft changes it too
            let before = super::migrate::listed(listed.migrations[..at].iter().filter(unlocked).map(|migration| migration.name));
            let changed = match before {
                Some(before) => format!(
                    "`{}`, or an unlocked migration before it ({before}), changed since this store recorded it. They're \
                     unlocked, so they may have been edited.",
                    last.name
                ),
                None => {
                    format!("`{}` changed since this store recorded it. It's unlocked, so it may have been edited.", last.name)
                }
            };
            bail!(
                "{changed} Restore the store's pre-migration backup, or delete a dev store created with it already listed, \
                 which has none."
            );
        }
        bail!(
            "This store's last migration is {}, which isn't in this build's list, and isn't the one the list's first \
             migration, `{}`, comes after. The store is older than the oldest migration this build has (open it with an \
             older release first), or it ran migrations this build doesn't have (a newer build, another branch, or an \
             unlocked migration edited since it ran).",
            last.described(),
            first.name
        )
    }

    /// Checks every entry against `state`, the spaces the store should hold at its position, as staging's check does.
    /// A space the state doesn't have but one of the `pending` migrations adds or renames onto is held to the
    /// migration's rule instead: an empty one is let through for it to replace, and one with rows refused.
    fn check_state(&self, state: &[GroupDecl], pending: &[MigrationDecl]) -> Result<()> {
        let mut expected = BTreeMap::new();
        for group in state {
            for space in group.spaces {
                let space_expected = Expected {
                    hash: space.hash,
                    type_name: short_type_name(space.type_text),
                    derived: space.derived,
                };
                expected.insert(format!("{}/{}", group.name, space.name), space_expected);
            }
        }
        let mut squatted: BTreeMap<&str, (&MigrationDecl, &OpDecl)> = BTreeMap::new();
        for migration in pending {
            for op in migration.ops {
                let onto = match (op.kind, op.to) {
                    (OpKind::Add, _) => op.space,
                    (OpKind::Rename, Some(to)) => to,
                    _ => continue,
                };
                squatted.entry(onto).or_insert((migration, op));
            }
        }
        self.check_against(&expected, None, &squatted)
    }

    /// Creates a fresh store, which starts at the end of `listed`: its last migration is the last listed one, or with
    /// none listed, the schema's `after`, with none run. A store that exists is left as it is.
    pub(crate) fn create(&mut self, listed: &Listed, startup: &Startup) -> Result<()> {
        if !startup.fresh {
            return Ok(());
        }
        // With none listed, it starts after the newest one pruned, whose name it never had
        let name = listed.migrations.last().map_or("", |migration| migration.name);
        let last = startup.identities.last().copied().or(listed.after).map(|identity| LastMigration {
            identity,
            name: name.to_owned(),
            applied_at: jiff::Timestamp::now().as_millisecond(),
            count: 0,
        });
        self.meta.create(&self.database, last)?;
        reached(CrashPoint::Created)
    }

    /// Backs the store up before its pending migrations run, with `back_up` taking the archive under the name it's
    /// given in `directory` and returning the name it landed under. Once a migration commits, the previous build
    /// refuses the store, so this is the only way back. A retry of an open that failed takes none while the archive it
    /// took of the store as it still is exists. Nothing is recorded until the archive has landed, so a crash before
    /// that only means the next attempt takes another.
    pub(crate) fn back_up(
        &mut self,
        startup: &Startup,
        directory: &Path,
        back_up: impl FnOnce(&str) -> Result<String>,
    ) -> Result<()> {
        if startup.pending() == 0 {
            return Ok(());
        }
        let identity = self.meta.last_migration().map(|last| last.identity);
        let size =
            |archive: &str| std::fs::metadata(directory.join(archive)).ok().filter(|file| file.is_file()).map(|file| file.len());
        if let Some(backup) = self.meta.pre_migration_backup()
            && backup.identity == identity
            && size(&backup.archive) == Some(backup.bytes)
        {
            info!("The store was backed up to `{}` before an earlier attempt at its migrations", backup.archive);
            return Ok(());
        }
        let number = self.meta.last_migration().map_or(0, |last| last.count) + 1;
        info!("Backing the store up before its migrations run");
        let archive = back_up(&format!("pre-migration-{number}{BACKUP_SUFFIX}"))?;
        let bytes = size(&archive).with_context(|| format!("The pre-migration backup `{archive}` didn't land"))?;
        info!("Backed the store up to `{archive}`");
        reached(CrashPoint::BackedUp)?;
        let mut writer = self.meta_writer();
        self.meta.record_backup(
            &mut writer,
            PreMigrationBackup {
                identity,
                archive,
                bytes,
            },
        )?;
        self.commit_meta(writer)?;
        reached(CrashPoint::BackupRecorded)
    }

    /// Runs every pending migration in order, each placing its targets as `history` does
    pub(crate) fn run_pending(&mut self, history: &Listed, startup: &Startup) -> Result<()> {
        let pending = startup.ran..startup.identities.len();
        if pending.is_empty() {
            return Ok(());
        }
        let names = listed(history.migrations[pending.clone()].iter().map(|migration| migration.name));
        match self.meta.last_migration() {
            Some(last) => info!("The store's last migration is {}, so it runs {}", last.described(), names.unwrap_or_default()),
            None => info!("The store has run no migrations, so it runs {}", names.unwrap_or_default()),
        }
        let count = pending.len();
        for (place, index) in pending.enumerate() {
            let run = Run {
                identity: startup.identities[index],
                place: (place + 1, count),
                placement: &history.placement,
            };
            (history.runners[index].run)(self, &run)?;
        }
        Ok(())
    }
}
