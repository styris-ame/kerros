//! 4.6, item 7: the pre-migration backup, taken whenever a migration is pending, a rename-only one included, only when
//! the config asks for it, refused with nowhere to put it, named by the store's count with a suffix when a number repeats, the newest three kept by when
//! they landed, skipped on a retry only while its archive is the store as it is, taken again after a crash before it was
//! recorded, and a store restored from one rerunning its migrations to the same store

use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use kerros::testkit::recovery::{differences, settled};
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening};
use kerros::{Database, DatabaseConfig};

use super::leftovers::R2Failing;
use super::*;

/// Checks the archive `name` of `store` holds `expected`, the store's keyspaces as they were before the open that took it
fn assert_holds(
    store: &TempStore,
    name: &str,
    expected: &std::collections::BTreeMap<String, kerros::testkit::store::Rows>,
) -> Result<()> {
    let restored = store.restored(name)?;
    assert_none(&format!("`{name}` against the store before the open"), &differences(expected, &restored.dump()?));
    Ok(())
}

#[test]
fn a_backup_is_taken_whenever_a_migration_is_pending_a_rename_only_one_included() -> Result<()> {
    let store = seeded(2_000)?;
    let mut taken = Vec::new();
    for (position, release) in RELEASES.iter().enumerate().skip(1) {
        let before = store.dump()?;
        release(&store)?;
        taken.push(archive(position as u64, 1));
        let kept: Vec<String> = taken.iter().rev().take(3).rev().cloned().collect();
        assert_eq!(store.archives()?, kept, "after the release at {position}, only the newest three are kept");
        assert_holds(&store, &archive(position as u64, 1), &before)?;
        assert_at(&store.raw()?, position, 2_000)?;
    }
    let archives = store.archives()?;
    opening::<R4>(&store)?;
    opening::<P2>(&store)?;
    assert_eq!(store.archives()?, archives, "nothing pending, nothing backed up");
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn migrations_run_without_a_backup_unless_the_config_asks_for_one() -> Result<()> {
    let store = seeded(1_000)?;
    let unasked = DatabaseConfig::new(store.path()).backup(&store.backup_settings());
    drop(Database::<R3>::open(unasked)?);
    assert_at(&store.raw()?, 3, 1_000)?;
    assert_eq!(store.archives()?, Vec::<String>::new(), "nothing backed up");
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_backup_asked_for_without_a_backup_path_is_refused() -> Result<()> {
    let store = store_at(1, 1_000)?;
    let unconfigured = |store: &TempStore| DatabaseConfig::new(store.path()).back_up_before_migrations(true);
    let pending = |pending: &str| {
        format!("{pending} pending, and the config asks for a backup before migrations run, but sets no backup path.")
    };
    let refused = store.refused(|| Database::<R2>::open(unconfigured(&store)).map(drop))?;
    assert_eq!(refused, pending("A migration is"));
    let refused = store.refused(|| Database::<P1>::open(unconfigured(&store)).map(drop))?;
    assert_eq!(refused, pending("3 migrations are"));
    drop(Database::<R1>::open(unconfigured(&store))?);
    assert_none("with nothing pending, no backup path is needed", &store.audit()?);
    Ok(())
}

/// Restoring an older archive puts the store back at a count it had, so the next archive's number is taken already, and
/// lands with a suffix. The restored store reruns the migrations to exactly the store the original became.
#[test]
fn a_store_restored_from_an_archive_reruns_its_migrations_and_its_next_archive_gets_a_suffix() -> Result<()> {
    let store = seeded(2_000)?;
    let at_zero = store.dump()?;
    opening::<R2>(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1)]);
    opening::<R4>(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(3, 1)]);

    let restored = store.restored(&archive(1, 1))?;
    assert_none("the restored store against the store at 0", &differences(&at_zero, &restored.dump()?));
    let raw = restored.raw()?;
    assert_eq!(last(&raw)?, None, "the restored store is back where it was");
    assert_at(&raw, 0, 2_000)?;
    drop(raw);
    opening::<R4>(&restored)?;
    assert_eq!(restored.archives()?, sorted([archive(1, 1), archive(1, 2), archive(3, 1)]), "a repeated number gets a suffix");
    assert_holds(&restored, &archive(1, 2), &at_zero)?;
    let both = differences(&settled(&store)?, &settled(&restored)?);
    assert_none("the restored store against the original once both ran", &both);

    let again = restored.restored(&archive(1, 1))?;
    opening::<R1>(&again)?;
    let kept = sorted([archive(1, 2), archive(1, 3), archive(3, 1)]);
    assert_eq!(again.archives()?, kept, "the next suffix, and the archive that landed first is the one that went");
    assert_none("the audit", &again.audit()?);
    Ok(())
}

/// Writes a stand-in archive `name` into the backup folder, landed `seconds_ago`, or ahead of now when that's negative
fn landed(store: &TempStore, name: &str, seconds_ago: i64) -> Result<()> {
    std::fs::create_dir_all(store.backups())?;
    let path = store.backups().join(name);
    std::fs::write(&path, name.as_bytes())?;
    let now = SystemTime::now();
    let when = match seconds_ago {
        ago if ago >= 0 => now - Duration::from_secs(ago.unsigned_abs()),
        ahead => now + Duration::from_secs(ahead.unsigned_abs()),
    };
    std::fs::File::options().write(true).open(&path)?.set_modified(when)?;
    Ok(())
}

#[test]
fn only_the_newest_three_pre_migration_archives_are_kept_by_landing_time_not_by_number() -> Result<()> {
    let store = store_at(1, 1_000)?;
    std::fs::remove_dir_all(store.backups())?;
    landed(&store, &archive(9, 1), 400)?;
    landed(&store, &archive(1, 1), 100)?;
    landed(&store, &archive(5, 1), 300)?;
    landed(&store, &archive(7, 2), 200)?;
    landed(&store, "backup_2020-01-01_00-00-00.tar.zst", 10_000)?;
    opening::<R2>(&store)?;
    let mut kept = vec![archive(1, 1), archive(2, 1), archive(7, 2), "backup_2020-01-01_00-00-00.tar.zst".to_owned()];
    kept.sort();
    assert_eq!(store.archives()?, kept, "the two that landed first went, whatever their numbers, and a scheduled one stays");
    Ok(())
}

#[test]
fn the_archive_just_taken_is_kept_even_when_others_look_newer() -> Result<()> {
    let store = store_at(1, 1_000)?;
    std::fs::remove_dir_all(store.backups())?;
    for (number, ahead) in [(4, 300), (5, 200), (6, 100)] {
        landed(&store, &archive(number, 1), -ahead)?;
    }
    opening::<R2>(&store)?;
    let mut kept = vec![archive(2, 1), archive(4, 1), archive(5, 1)];
    kept.sort();
    assert_eq!(store.archives()?, kept, "the one with the oldest time went, and the one just taken stayed");
    assert_at(&store.raw()?, 2, 1_000)
}

/// A failed open leaves its archive recorded, and a retry skips the backup while that archive is there as it landed
/// and the store is still at the migration it was taken at
#[test]
fn a_retry_skips_the_backup_only_while_the_recorded_archive_is_the_store_as_it_is() -> Result<()> {
    let store = store_at(1, 1_000)?;
    let fail = |store: &TempStore| opening::<R2Failing>(store).err().context("the failing build ran").map(drop);
    fail(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)]);
    let recorded = store.raw()?.meta()?.pre_migration_backup;
    assert_eq!(recorded.as_deref(), Some(archive(2, 1).as_str()));
    fail(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)], "the retry took no backup");

    std::fs::remove_file(store.backups().join(archive(2, 1)))?;
    fail(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)], "its archive gone, the retry took another");

    std::fs::write(store.backups().join(archive(2, 1)), b"replaced")?;
    fail(&store)?;
    let three = sorted([archive(1, 1), archive(2, 1), archive(2, 2)]);
    assert_eq!(store.archives()?, three, "its archive replaced, another");
    fail(&store)?;
    assert_eq!(store.archives()?, three);

    opening::<R2>(&store)?;
    assert_eq!(store.archives()?, three, "the fixed build found it backed up");
    let raw = store.raw()?;
    assert_eq!(raw.meta()?.pre_migration_backup, None, "the open that succeeded forgot the archive");
    assert_at(&raw, 2, 1_000)?;
    assert_none("the audit", &raw.audit()?);
    Ok(())
}

/// When an earlier pending migration committed before a later one failed, the store isn't what the archive holds any
/// more, so the retry backs up again, numbered by the new count, and the one after skips it
#[test]
fn a_retry_backs_up_again_once_an_earlier_pending_migration_has_committed() -> Result<()> {
    let store = store_at(0, 1_000)?;
    let fail = |store: &TempStore| opening::<R2Failing>(store).err().context("the failing build ran").map(drop);
    fail(&store)?;
    assert_eq!(last(&store.raw()?)?, last_at(1, 1), "`WidenCounts` committed before `SplitLabels` failed");
    assert_eq!(store.archives()?, [archive(1, 1)]);
    fail(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)], "the store moved on, so it's backed up again");
    fail(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)]);
    opening::<R4>(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)]);
    assert_at(&store.raw()?, 4, 1_000)
}

/// A crash once the archive landed but before it's recorded leaves an archive no record names, so the next start takes
/// another, under a suffix. One once it's recorded leaves the record, and the next start skips the backup.
#[test]
fn a_crash_around_the_backup_takes_another_only_when_the_first_wasnt_recorded() -> Result<()> {
    let store = store_at(1, 1_000)?;
    store.crash(opening::<R2>, CrashPoint::BackedUp, 1)?;
    assert_eq!(store.raw()?.meta()?.pre_migration_backup, None);
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)]);
    store.crash(opening::<R2>, CrashPoint::BackupRecorded, 1)?;
    let two = sorted([archive(1, 1), archive(2, 1), archive(2, 2)]);
    assert_eq!(store.archives()?, two, "the unrecorded archive was taken again");
    assert_eq!(store.raw()?.meta()?.pre_migration_backup.as_deref(), Some(archive(2, 2).as_str()));
    opening::<R2>(&store)?;
    assert_eq!(store.archives()?, two, "the recorded archive is the store as it is, so no other is taken");
    let raw = store.raw()?;
    assert_at(&raw, 2, 1_000)?;
    assert_none("the audit", &raw.audit()?);
    Ok(())
}

/// A crash while the backup is staged leaves a copy of the whole store in the backup folder. The next open clears it
/// whatever it does, since the release before, which has nothing to back up, would otherwise leave it there for good.
#[test]
fn regression_a_backup_cut_short_leaves_no_copy_of_the_store_behind_even_when_nothing_runs_next() -> Result<()> {
    let staging = |store: &TempStore| store.backups().join("pre-migration.staging");
    for next in [opening::<R1>, opening::<R2>] {
        let store = store_at(1, 2_000)?;
        store.crash(opening::<R2>, CrashPoint::BackingUp, 1)?;
        assert!(staging(&store).join("export").is_dir(), "the crash left the backup staged");
        assert_eq!(store.archives()?, [archive(1, 1), "pre-migration.staging".to_owned()], "and nothing landed");
        assert_vetoed::<R1>(&store)?;
        next(&store)?;
        assert!(!staging(&store).exists(), "the next open cleared what was staged");
        assert_none("the audit", &store.audit()?);
    }
    Ok(())
}
