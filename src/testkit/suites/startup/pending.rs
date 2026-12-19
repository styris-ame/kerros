//! Several pending migrations in one start: each validated first against empty handles, a later one reading what an
//! earlier one made, a build that reads eagerly in its body, and a description that only goes wrong on real rows, which
//! the run catches with the migrations before it committed

use anyhow::{Context, Result};
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening, take_trace};

use super::*;

/// The topics' length in all, as `TopicShares` reads it
fn total(count: u32) -> u64 {
    labels(count).iter().map(|(_, label)| label.len() as u64).sum()
}

/// Opens the store at `position` with the full list and checks every pending migration ran in the one start, the last
/// reading in its build's body nothing during validation and every topic when it ran
fn run_to_the_end(position: usize) -> Result<()> {
    let store = store_at(position, 2_000)?;
    take_reads();
    take_trace();
    opening::<R4>(&store)?;
    let described = take_trace().iter().filter(|point| **point == CrashPoint::Described).count();
    assert_eq!(described, 4 - position, "from {position}, every pending migration runs in the one start");
    assert_eq!(
        take_reads(),
        [(0, 0), (2_000, total(2_000))],
        "from {position}: validation reads nothing, the run every topic"
    );
    let raw = store.raw()?;
    assert_at(&raw, 4, 2_000)?;
    assert_eq!(last(&raw)?, last_at(4, 4));
    assert_none("the audit", &raw.audit()?);
    drop(raw);
    let taken = if position == 0 {
        vec![archive(1, 1)]
    } else {
        vec![archive(1, 1), archive(position as u64 + 1, 1)]
    };
    assert_eq!(store.archives()?, taken, "from {position}, one backup for the start");
    Ok(())
}

#[test]
fn several_pending_migrations_run_in_one_start_a_later_one_reading_what_earlier_ones_made() -> Result<()> {
    run_to_the_end(0)?;
    run_to_the_end(1)
}

#[test]
fn a_build_reading_eagerly_in_its_body_reads_nothing_during_validation_and_real_rows_when_it_runs() -> Result<()> {
    run_to_the_end(3)
}

#[test]
fn a_fresh_store_describes_every_listed_migration_against_empty_handles_and_runs_none() -> Result<()> {
    let store = TempStore::new()?;
    take_reads();
    opening::<R4>(&store)?;
    assert_eq!(take_reads(), [(0, 0)], "the fresh store's check describes it once, and nothing runs");
    Ok(())
}

// A description that depends on the rows it reads

#[derive(SpaceGroup)]
pub struct Ledger {
    pub counts: WideCounts,
}

#[derive(SpaceGroup)]
pub struct CopiedLedger {
    pub counts: WideCounts,
    pub copies: WideCounts,
}

#[derive(Schema)]
pub struct Ledger0 {
    pub ledger: Ledger,
}

#[derive(kerros::Migration)]
#[migration(group = ledger)]
pub struct CopyCounts {
    counts: Read<WideCounts>,
    copies: Add<WideCounts>,
}

impl Migration for CopyCounts {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            copies: old.counts.copy(),
        }
    }
}

/// Starts the copies over when there are any, misdeclared, since that drops their rows unread, but only on real rows:
/// against the empty handles of validation it copies them
#[derive(kerros::Migration)]
#[migration(group = ledger)]
pub struct ResetCopies {
    copies: Change<WideCounts, WideCounts>,
}

impl Migration for ResetCopies {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let any = old.copies.iter(&NoTx).next().is_some();
        Self::New {
            copies: if any {
                kerros::Build::empty()
            } else {
                old.copies.copy()
            },
        }
    }
}

#[derive(Schema)]
#[schema(migrations = [CopyCounts])]
pub struct Ledger1 {
    pub ledger: CopiedLedger,
}

#[derive(Schema)]
#[schema(migrations = [CopyCounts, ResetCopies])]
pub struct Ledger2 {
    pub ledger: CopiedLedger,
}

/// Validation describes `ResetCopies` against empty handles, where it copies its rows, so it's refused only once
/// `CopyCounts` before it committed. The store is left after `CopyCounts`, sound, and backed up again at the next start,
/// since its archive holds the store from before `CopyCounts`.
#[test]
fn a_description_that_changes_with_real_rows_is_refused_when_it_runs_leaving_the_store_after_the_one_before() -> Result<()> {
    let store = TempStore::new()?;
    let counts: Vec<(u32, u64)> = (0..2_000).map(|id| (id, u64::from(id) * 7)).collect();
    store.with::<Ledger0, _>(|database| seed(database, &database.ledger.counts, counts.clone()).map(drop))?;
    let message = "migration `ResetCopies` changes `ledger/copies`, but its builder doesn't read its old rows (it's \
                   `Build::empty()`, fixed rows or built from other spaces). Use `Discard` and declare it again if it's \
                   meant to start over.";
    for (start, archives) in
        [(1, vec![archive(1, 1)]), (2, vec![archive(1, 1), archive(2, 1)]), (3, vec![archive(1, 1), archive(2, 1)])]
    {
        let error = format!("{:#}", opening::<Ledger2>(&store).err().context("the misdeclared migration ran")?);
        assert_eq!(error, message, "start {start}");
        assert_eq!(store.archives()?, archives, "start {start}");
        let raw = store.raw()?;
        let meta = raw.meta()?;
        assert_eq!(meta.last_migration.map(|last| (last.name, last.count)), Some(("CopyCounts".to_owned(), 1)), "start {start}");
        assert_eq!(meta.in_progress, None, "start {start}: refused before it reserved anything");
        assert_eq!(raw.typed_rows::<WideCounts>("ledger/copies")?, counts, "start {start}: `CopyCounts` committed in full");
    }
    opening::<Ledger1>(&store)?;
    assert_none("the audit once the release before opened it", &store.audit()?);
    Ok(())
}
