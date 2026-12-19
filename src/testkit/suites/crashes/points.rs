//! A crash at every point an open running the migration reaches, from the backup to `finish`, a migration's own points
//! at several hits each, for every shape

use anyhow::{Result, ensure};
use kerros::testkit::CrashPoint;
use kerros::testkit::recovery::Attempt;

use super::*;

/// The points a migration reaches between describing its targets and freeing what they replaced, when it builds any
const MIGRATION: [CrashPoint; 8] = [
    CrashPoint::Described,
    CrashPoint::Reserving,
    CrashPoint::Reserved,
    CrashPoint::Building,
    CrashPoint::Built,
    CrashPoint::MigrationCommitted,
    CrashPoint::MigrationSynced,
    CrashPoint::MigrationFreed,
];

/// Crashes `shape` at every point and hit [`Recovery::crash_points`] picks, each on a store of its own, and checks
/// where each crash left the store and that the next open finishes it as the open with no crash did
fn crash_everywhere(shape: &Shape, wanted: &[CrashPoint]) -> Result<()> {
    let recovery = shape.recovery()?;
    let reached = recovery.reached();
    println!("{} reaches {reached:?}", shape.name);
    for point in wanted {
        ensure!(reached.iter().any(|(seen, _)| seen == point), "{} never reaches {point:?}", shape.name);
    }
    let building = reached.iter().find(|(point, _)| *point == CrashPoint::Building).map_or(0, |(_, hits)| *hits);
    ensure!(
        !wanted.contains(&CrashPoint::Building) || building >= 4,
        "{} builds in {building} batches, too few to crash between several",
        shape.name
    );
    for (point, hit) in recovery.crash_points() {
        let (sides, _) = recovery.attempt(&[Attempt::Crash(shape.migrate, point, hit)])?;
        println!("{}: a crash at {point:?} (hit {hit}) left the store {:?} the migration", shape.name, sides[0]);
        if let Some(side) = expected_side(point) {
            assert_eq!(sides[0], side, "{}: a crash at {point:?} (hit {hit})", shape.name);
        }
    }
    Ok(())
}

#[test]
fn a_split_crashed_at_every_point_reruns_to_the_same_store() -> Result<()> {
    crash_everywhere(&SPLIT, &MIGRATION)
}

#[test]
fn a_merge_crashed_at_every_point_reruns_to_the_same_store() -> Result<()> {
    crash_everywhere(&MERGE, &MIGRATION)
}

#[test]
fn a_fold_crashed_at_every_point_reruns_to_the_same_store() -> Result<()> {
    crash_everywhere(&FOLD, &MIGRATION)
}

#[test]
fn dedicated_targets_crashed_at_every_point_rerun_to_the_same_store() -> Result<()> {
    crash_everywhere(&DEDICATED, &MIGRATION)
}

/// A rename builds nothing, so it reserves nothing: it has no points between describing and committing but `Built`.
/// Its new name lives in a tree of its own, so staging moves it after the commit, and the move's points come too.
#[test]
fn a_rename_crashed_at_every_point_including_the_move_after_it_finishes_the_same() -> Result<()> {
    let wanted = [
        CrashPoint::Described,
        CrashPoint::Built,
        CrashPoint::MigrationCommitted,
        CrashPoint::MigrationSynced,
        CrashPoint::MigrationFreed,
        CrashPoint::Copied,
        CrashPoint::Committed,
        CrashPoint::Synced,
    ];
    let reached = RENAME.recovery()?.reached();
    for point in [CrashPoint::Reserving, CrashPoint::Reserved, CrashPoint::Building] {
        ensure!(!reached.iter().any(|(seen, _)| *seen == point), "a rename reaches {point:?}, but reserves nothing");
    }
    crash_everywhere(&RENAME, &wanted)
}

/// A store of dedicated spaces alone has no `shared`, so a crash once the ids are reserved and before any target exists
/// leaves a target in a `shared` that was never made, which the cleanup has to pass over
#[test]
fn targets_in_a_shared_not_made_yet_crashed_at_every_point_rerun_to_the_same_store() -> Result<()> {
    crash_everywhere(&FIRST_SHARED, &MIGRATION)
}
