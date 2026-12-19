//! Crashes that come one after another: at the same point twice in a row, inside the cleanup of the attempt before, and
//! with the builder's code fixed between attempts, which always rebuilds everything

use anyhow::Result;
use kerros::testkit::CrashPoint;
use kerros::testkit::recovery::{Attempt, Side};

use super::*;

/// The points before the commit, where a second attempt reaches the point again
const BEFORE_COMMIT: [(CrashPoint, u64); 6] = [
    (CrashPoint::BackedUp, 1),
    (CrashPoint::Reserving, 1),
    (CrashPoint::Reserved, 1),
    (CrashPoint::Building, 2),
    (CrashPoint::Building, 4),
    (CrashPoint::Built, 1),
];

/// Crashes `shape` twice in a row at each point before the commit, and twice between the commit and its sync when the
/// first crash lost the commit
fn crash_twice(shape: &Shape, points: &[(CrashPoint, u64)]) -> Result<()> {
    let recovery = shape.recovery()?;
    for (point, hit) in points.iter().copied() {
        let crash = Attempt::Crash(shape.migrate, point, hit);
        let (sides, _) = recovery.attempt(&[crash, crash])?;
        assert_eq!(sides, [Side::Before, Side::Before], "{}: twice at {point:?} (hit {hit})", shape.name);
    }
    let committed = Attempt::Crash(shape.migrate, CrashPoint::MigrationCommitted, 1);
    let (sides, _) = recovery.attempt(&[committed])?;
    match sides[0] {
        Side::Before => {
            let (sides, _) = recovery.attempt(&[committed, committed])?;
            println!("{}: twice between the commit and its sync left the store {sides:?}", shape.name);
        }
        Side::After => println!("{}: the commit survived its crash, so a second open never reaches it", shape.name),
    }
    Ok(())
}

#[test]
fn a_split_crashed_twice_at_each_point_reruns_to_the_same_store() -> Result<()> {
    crash_twice(&SPLIT, &BEFORE_COMMIT)
}

#[test]
fn a_merge_crashed_twice_at_each_point_reruns_to_the_same_store() -> Result<()> {
    crash_twice(&MERGE, &BEFORE_COMMIT)
}

#[test]
fn a_fold_crashed_twice_at_each_point_reruns_to_the_same_store() -> Result<()> {
    crash_twice(&FOLD, &BEFORE_COMMIT)
}

#[test]
fn dedicated_targets_crashed_twice_at_each_point_rerun_to_the_same_store() -> Result<()> {
    crash_twice(&DEDICATED, &BEFORE_COMMIT)
}

#[test]
fn a_rename_crashed_twice_at_each_point_finishes_the_same() -> Result<()> {
    crash_twice(&RENAME, &[(CrashPoint::BackedUp, 1), (CrashPoint::Described, 1), (CrashPoint::Built, 1)])
}

/// A crash mid-build leaves targets to throw away, and the next open crashes while throwing them away, before and after
/// syncing what it emptied, twice in a row, since the record goes last. A crash once it handed the ids back finished the
/// cleanup, so it comes again only after another crash mid-build. Each time the store is still exactly at the migration
/// before, and the open after that reruns it on the same ids.
fn crash_while_cleaning_up(shape: &Shape) -> Result<()> {
    let recovery = shape.recovery()?;
    let building = Attempt::Crash(shape.migrate, CrashPoint::Building, 2);
    let crash = |point| Attempt::Crash(shape.migrate, point, 1);
    let sequences = [
        [building, crash(CrashPoint::Emptying), crash(CrashPoint::Emptying), building],
        [building, crash(CrashPoint::Emptied), crash(CrashPoint::Emptied), building],
        [building, crash(CrashPoint::CleanedUp), building, crash(CrashPoint::CleanedUp)],
    ];
    for attempts in sequences {
        let (sides, _) = recovery.attempt(&attempts)?;
        assert!(sides.iter().all(|side| *side == Side::Before), "{}: {sides:?}", shape.name);
    }
    Ok(())
}

#[test]
fn a_crash_while_throwing_a_split_away_repeats_cleanly() -> Result<()> {
    crash_while_cleaning_up(&SPLIT)
}

#[test]
fn a_crash_while_throwing_dedicated_targets_away_repeats_cleanly() -> Result<()> {
    crash_while_cleaning_up(&DEDICATED)
}

#[test]
fn a_crash_while_throwing_a_fold_away_repeats_cleanly() -> Result<()> {
    crash_while_cleaning_up(&FOLD)
}

/// The builder as first written crashes mid-build, or fails, and the fixed build runs next: everything is rebuilt by the
/// fixed code, and nothing the first one wrote survives. Both builds have the same declaration, so the same identity,
/// as editing a builder's code leaves it.
fn fixed_between_attempts(shape: &Shape) -> Result<()> {
    let broken = shape.broken.expect("the shape has a broken builder");
    let recovery = shape.recovery()?;
    let sequences: [(&str, Vec<Attempt>); 5] = [
        ("a crash mid-build", vec![Attempt::Crash(broken, CrashPoint::Building, 2)]),
        ("a crash once its ids are reserved", vec![Attempt::Crash(broken, CrashPoint::Reserved, 1)]),
        ("a failure", vec![Attempt::Fail(broken)]),
        (
            "a failure, then a crash of the fixed build",
            vec![Attempt::Fail(broken), Attempt::Crash(shape.migrate, CrashPoint::Building, 2)],
        ),
        (
            "a crash mid-build, a failure, and a crash cleaning up after it",
            vec![
                Attempt::Crash(broken, CrashPoint::Building, 1),
                Attempt::Fail(broken),
                Attempt::Crash(shape.migrate, CrashPoint::Emptied, 1),
            ],
        ),
    ];
    for (what, attempts) in sequences {
        let (sides, _) = recovery.attempt(&attempts)?;
        assert!(sides.iter().all(|side| *side == Side::Before), "{}, {what}: {sides:?}", shape.name);
    }
    Ok(())
}

#[test]
fn a_split_fixed_between_attempts_rebuilds_everything() -> Result<()> {
    fixed_between_attempts(&SPLIT)
}

#[test]
fn a_merge_fixed_between_attempts_rebuilds_everything() -> Result<()> {
    fixed_between_attempts(&MERGE)
}

#[test]
fn a_fold_fixed_between_attempts_rebuilds_everything() -> Result<()> {
    fixed_between_attempts(&FOLD)
}

#[test]
fn dedicated_targets_fixed_between_attempts_rebuild_everything() -> Result<()> {
    fixed_between_attempts(&DEDICATED)
}

#[test]
fn a_fixed_build_has_the_identity_the_first_build_ran_under() {
    use kerros::testkit::Identity;

    assert_eq!(SplitNotes::IDENTITY, SplitNotesBroken::IDENTITY);
    assert_eq!(MergeTags::IDENTITY, MergeTagsFailing::IDENTITY);
    assert_eq!(FoldPins::IDENTITY, FoldPinsBroken::IDENTITY);
    assert_eq!(PinEntries::IDENTITY, PinEntriesBroken::IDENTITY);
}

#[test]
fn a_crash_while_throwing_targets_in_a_shared_not_made_yet_away_repeats_cleanly() -> Result<()> {
    crash_while_cleaning_up(&FIRST_SHARED)?;
    fixed_between_attempts(&FIRST_SHARED)
}
