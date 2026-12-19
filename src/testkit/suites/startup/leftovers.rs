//! 4.6, item 6: a migration that didn't commit is thrown away only once `on_validated` has passed, before the backup,
//! its ids emptied and handed back with their trees' records, however often it fails, and a crash inside the cleanup
//! repeats it

use anyhow::{Context, Result};
use kerros::testkit::recovery::{Attempt, Recovery, Side, Snapshot};
use kerros::testkit::{CrashPoint, Raw, assert_none, env_or, opening, take_trace};

use super::*;

mod failing {
    use super::*;

    /// `SplitLabels` with a bug, failing on the second label it reads
    #[derive(kerros::Migration)]
    #[migration(group = contacts)]
    pub struct SplitLabels {
        labels: Remove<Text>,
        tags: Add<Text>,
        flags: Add<Flags>,
    }

    impl Migration for SplitLabels {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: old.labels.map(|id, label| match id {
                    1 => bail!("label {id} breaks the builder"),
                    _ => Ok(label),
                }),
                flags: old.labels.map(|_, label| Ok(flagged(&label))),
            }
        }
    }
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, failing::SplitLabels])]
pub struct R2Failing {
    pub contacts: State2,
}

#[derive(SpaceGroup)]
pub struct State1Plus {
    pub counts: WideCounts,
    pub labels: Text,
    pub extra: Counts,
}

/// [`R1`] with a space added, which needs no migration
#[derive(Schema)]
#[schema(migrations = [WidenCounts])]
pub struct R1Plus {
    pub contacts: State1Plus,
}

/// Rows enough that `SplitLabels` commits two batches before its last. A crash right after a batch's commit loses the
/// tail of what it wrote, and recovery drops a batch cut short whole, so only a crash after the second leaves rows.
const ROWS: u32 = 6_000;

/// The ids a migration in progress reserved, by id, with the tree of each
fn reserved(raw: &Raw) -> Result<Vec<(u16, String)>> {
    Ok(raw.meta()?.in_progress.context("no migration is in progress")?.1)
}

/// How many rows `shared` holds under `id`
fn shared_rows(raw: &Raw, id: u16) -> Result<usize> {
    Ok(raw.rows_under("shared", &id.to_be_bytes())?.len())
}

#[test]
fn a_leftover_is_thrown_away_only_after_on_validated_handing_its_ids_and_trees_records_back() -> Result<()> {
    let store = store_at(1, ROWS)?;
    let before = Snapshot::of(&store.raw()?)?;
    let first = before.next_space_id.context("the store has a next id")? as u16;
    store.crash(opening::<R2>, CrashPoint::Building, 2)?;

    let raw = store.raw()?;
    let ids = reserved(&raw)?;
    let tree = format!("space#{}", first + 1);
    assert_eq!(ids, [(first, "shared".to_owned()), (first + 1, tree.clone())], "the tags in `shared`, the flags in a tree");
    assert!(shared_rows(&raw, first)? > 0 && !raw.rows(&tree)?.is_empty(), "the crash left rows built under both");
    raw.plant_tree_record(&tree, &kerros::testkit::world::dedicated())?;
    drop(raw);

    assert_vetoed::<R2>(&store)?;
    assert_vetoed::<R1>(&store)?;
    assert_eq!(reserved(&store.raw()?)?, ids, "the vetoed opens left the leftover as it was");

    take_trace();
    opening::<R1>(&store)?;
    let trace = take_trace();
    assert!(trace.starts_with(&[CrashPoint::Emptying, CrashPoint::Emptied, CrashPoint::CleanedUp]), "{trace:?}");
    assert!(!trace.contains(&CrashPoint::BackedUp), "the release before has nothing to back up for: {trace:?}");
    let raw = store.raw()?;
    let meta = raw.meta()?;
    assert_eq!(meta.in_progress, None);
    assert_eq!(meta.next_space_id, before.next_space_id, "the ids are handed back");
    assert!(!raw.exists(&tree) && !meta.trees.contains_key(&tree), "the flags' tree and its record are gone");
    assert_eq!(shared_rows(&raw, first)?, 0, "the tags' rows are gone from `shared`");
    let now = Snapshot::of(&raw)?;
    assert_eq!((&now.last, &now.entries, &now.rows), (&before.last, &before.entries, &before.rows));
    assert_none("the audit", &raw.audit()?);
    drop(raw);

    opening::<R1Plus>(&store)?;
    let raw = store.raw()?;
    assert_eq!(raw.meta()?.spaces["contacts/extra"].id, first, "a space added next takes the first id handed back");
    assert_none("the audit", &raw.audit()?);
    Ok(())
}

#[test]
fn the_leftover_is_thrown_away_before_the_backup_so_the_archive_never_holds_it() -> Result<()> {
    let store = store_at(1, ROWS)?;
    let before = Snapshot::of(&store.raw()?)?;
    store.crash(opening::<R2>, CrashPoint::Building, 2)?;
    opening::<R2>(&store)?;
    assert_at(&store.raw()?, 2, ROWS)?;
    let restored = store.restored(&archive(2, 1))?;
    let raw = restored.raw()?;
    assert_eq!(raw.meta()?.in_progress, None, "the archive holds no migration in progress");
    assert_eq!(Snapshot::of(&raw)?, before, "the archive holds the store exactly as it was before the attempts");
    assert_none("the audit of the archive", &raw.audit()?);
    Ok(())
}

/// A start that fails every time, as under a service manager restarting it, reserves the same ids each time, since the
/// next start hands them back, and takes one backup, since every retry finds the store as its archive holds it
#[test]
fn a_migration_failing_on_a_thousand_starts_costs_no_ids_and_takes_one_backup() -> Result<()> {
    let starts: u32 = env_or("TESTKIT_FAILING_STARTS", 1_000);
    let store = store_at(1, 1_000)?;
    let before = Snapshot::of(&store.raw()?)?;
    let first = before.next_space_id.context("the store has a next id")?;
    let message = format!(
        "migration `SplitLabels`, building `contacts/tags` from `contacts/labels`, at the key {:08x}: label 1 breaks the \
         builder",
        1
    );
    let mut ids = None;
    for start in 1..=starts {
        let error = format!("{:#}", opening::<R2Failing>(&store).err().context("the failing build ran")?);
        assert_eq!(error, message, "start {start}");
        if start <= 3 || start % 100 == 0 || start == starts {
            let raw = store.raw()?;
            let now = reserved(&raw)?;
            assert_eq!(now.iter().map(|(id, _)| u32::from(*id)).collect::<Vec<_>>(), [first, first + 1], "start {start}");
            match &ids {
                None => ids = Some(now),
                Some(ids) => assert_eq!(&now, ids, "start {start}"),
            }
            assert_eq!(raw.meta()?.next_space_id, Some(first + 2), "start {start}: only the attempt's own ids are taken");
            drop(raw);
            assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)], "start {start}: one backup for every start");
        }
    }
    println!("{starts} starts failed, each on the same two ids");

    opening::<R2>(&store)?;
    assert_eq!(store.archives()?, [archive(1, 1), archive(2, 1)], "the fixed build finds the store as backed up");
    let raw = store.raw()?;
    let meta = raw.meta()?;
    assert_eq!(meta.next_space_id, Some(first + 2));
    let mut taken: Vec<u32> = ["contacts/tags", "contacts/flags"].iter().map(|space| u32::from(meta.spaces[*space].id)).collect();
    taken.sort_unstable();
    assert_eq!(taken, [first, first + 1], "the fixed build takes the ids every failed start handed back");
    assert_at(&raw, 2, 1_000)?;
    assert_none("the audit", &raw.audit()?);
    Ok(())
}

/// Ids reserved by a migration that didn't commit, with more taken since, which can't be rewound past
#[test]
fn a_leftover_whose_ids_were_passed_since_is_thrown_away_leaving_them_unused() -> Result<()> {
    let store = store_at(1, 1_000)?;
    let raw = store.raw()?;
    let first = raw.meta()?.next_space_id.context("the store has a next id")?;
    let (shared, own) = (first as u16, first as u16 + 1);
    let tree = format!("space#{own}");
    raw.plant_migration_in_progress(identity(2).context("an identity")?, &[(shared, "shared"), (own, &tree)])?;
    raw.plant_next_space_id(first + 5)?;
    raw.insert("shared", &[&shared.to_be_bytes()[..], b"left"].concat(), b"behind")?;
    raw.insert(&tree, b"left", b"behind")?;
    drop(raw);
    opening::<R1>(&store)?;
    let raw = store.raw()?;
    let meta = raw.meta()?;
    assert_eq!(meta.in_progress, None);
    assert_eq!(meta.next_space_id, Some(first + 5), "ids taken since are never handed out again");
    assert!(!raw.exists(&tree));
    assert_eq!(shared_rows(&raw, shared)?, 0);
    assert_at(&raw, 1, 1_000)?;
    assert_none("the audit", &raw.audit()?);
    Ok(())
}

/// A crash inside the cleanup, by the release that runs the migration or the one before, leaves the store at the
/// migration before every time, and the cleanup repeats until one finishes it
#[test]
fn a_crash_inside_the_cleanup_repeats_it_cleanly() -> Result<()> {
    let recovery = Recovery::new(store_at(1, ROWS)?, opening::<R2>)?;
    assert_at(&recovery.clean().raw()?, 2, ROWS)?;
    let attempts = [
        Attempt::Crash(opening::<R2>, CrashPoint::Building, 2),
        Attempt::Crash(opening::<R2>, CrashPoint::Emptying, 1),
        Attempt::Crash(opening::<R2>, CrashPoint::Emptying, 1),
        Attempt::Crash(opening::<R1>, CrashPoint::Emptied, 1),
        Attempt::Crash(opening::<R1>, CrashPoint::Emptied, 1),
        Attempt::Crash(opening::<R2>, CrashPoint::CleanedUp, 1),
        Attempt::Crash(opening::<R2>, CrashPoint::Building, 2),
        Attempt::Crash(opening::<R1>, CrashPoint::CleanedUp, 1),
    ];
    let (sides, _) = recovery.attempt(&attempts)?;
    assert!(sides.iter().all(|side| *side == Side::Before), "{sides:?}");
    Ok(())
}

/// Every open of a store with a leftover writes nothing until `on_validated` has passed, whatever its build lists
#[test]
fn nothing_is_written_before_on_validated_with_a_leftover() -> Result<()> {
    let store = store_at(1, ROWS)?;
    store.crash(opening::<R2>, CrashPoint::Building, 2)?;
    assert_vetoed::<R1>(&store)?;
    assert_vetoed::<R2>(&store)?;
    assert_vetoed::<R4>(&store)?;
    assert_vetoed::<P1>(&store)?;
    assert_vetoed::<R2Failing>(&store)?;
    opening::<R2>(&store)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

/// A migration needing more ids than are left fails before it reserves any, so the store is left as it was and costs
/// none, and one needing exactly the ids left takes the last of them
#[test]
fn a_migration_needing_more_ids_than_are_left_fails_before_reserving_any() -> Result<()> {
    let store = store_at(1, 1_000)?;
    store.raw()?.plant_next_space_id(65_535)?;
    let error = format!("{:#}", opening::<R2>(&store).err().context("the migration ran")?);
    assert_eq!(error, "Every one of the 65,536 space ids has been used, so no new space can be added");
    let raw = store.raw()?;
    let meta = raw.meta()?;
    assert_eq!(meta.in_progress, None, "nothing was reserved");
    assert_eq!(meta.next_space_id, Some(65_535));
    assert_eq!(last(&raw)?, last_at(1, 1));
    assert_at(&raw, 1, 1_000)?;
    raw.plant_next_space_id(65_534)?;
    drop(raw);

    opening::<R2>(&store)?;
    let raw = store.raw()?;
    let meta = raw.meta()?;
    let mut taken: Vec<u16> = ["contacts/tags", "contacts/flags"].iter().map(|space| meta.spaces[*space].id).collect();
    taken.sort_unstable();
    assert_eq!(taken, [65_534, 65_535], "the last two ids");
    assert_eq!(meta.next_space_id, Some(65_536));
    assert_at(&raw, 2, 1_000)?;
    assert_none("the audit", &raw.audit()?);
    Ok(())
}
