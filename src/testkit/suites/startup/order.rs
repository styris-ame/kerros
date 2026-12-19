//! 4.6's items in the order an open goes through them, seen from the points it reaches, and nothing written before
//! `on_validated` in any kind of start

use anyhow::{Context, Result};
use kerros::Database;
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening, take_trace};

use super::leftovers::R2Failing;
use super::*;

/// The item of 4.6 an open is at when it reaches `point`
fn item(point: CrashPoint) -> u8 {
    use CrashPoint::*;
    match point {
        Creating | Created => 5,
        Emptying | Emptied | CleanedUp => 6,
        BackingUp | BackedUp | BackupRecorded => 7,
        Described | Reserving | Reserved | Building | Built | MigrationCommitted | MigrationSynced | MigrationFreed => 8,
        Staged | Copying | Copied | Committed | Synced => 9,
        Unrecorded | TreesDropped | Swept => 10,
    }
}

/// The items `trace` went through, each once, in the order it reached them
fn items(trace: &[CrashPoint]) -> Vec<u8> {
    let mut items: Vec<u8> = trace.iter().map(|point| item(*point)).collect();
    assert!(items.is_sorted(), "the open went back to an earlier item: {trace:?}");
    items.dedup();
    items
}

/// Opens `store` as `S`, checking in `on_validated` that nothing was reached or written yet, and returns every point the
/// open reached
fn traced<S: Schema>(store: &TempStore) -> Result<Vec<CrashPoint>> {
    // fjall replays and rotates its journal the first time it opens after a write, so the files are taken as it leaves them
    let before = match store.path().exists() {
        true => {
            drop(store.raw()?);
            Some(store.files()?)
        }
        false => None,
    };
    take_trace();
    let database = Database::<S>::open_with(store.config(), || {
        let reached = take_trace();
        anyhow::ensure!(reached.is_empty(), "the open reached {reached:?} before `on_validated`");
        if let Some(before) = &before {
            let now = store.files()?;
            let changed: Vec<&String> =
                before.keys().chain(now.keys()).filter(|name| before.get(*name) != now.get(*name)).collect();
            anyhow::ensure!(changed.is_empty(), "the open changed {changed:?} before `on_validated`");
        }
        Ok(())
    })?;
    drop(database);
    Ok(take_trace())
}

/// A store with a migration left in progress and three pending goes through every item, each once and in order: the
/// leftover thrown away, the backup, each migration in turn, and `finish`. The attempt that crashed took a backup, which
/// is deleted, or the retry would rightly skip it.
#[test]
fn an_open_goes_through_every_item_in_order() -> Result<()> {
    let store = store_at(1, 6_000)?;
    store.crash(opening::<R2>, CrashPoint::Building, 2)?;
    std::fs::remove_dir_all(store.backups())?;
    let trace = traced::<R4>(&store)?;
    println!("{trace:?}");
    assert_eq!(items(&trace), [6, 7, 8, 10]);
    let migrations: Vec<CrashPoint> = trace.iter().copied().filter(|point| item(*point) == 8).collect();
    let runs: Vec<&[CrashPoint]> = migrations.split_inclusive(|point| *point == CrashPoint::MigrationFreed).collect();
    assert_eq!(runs.len(), 3, "three migrations ran, one after another");
    for run in &runs {
        let order: Vec<CrashPoint> = run.iter().copied().filter(|point| *point != CrashPoint::Building).collect();
        let reserves = order.contains(&CrashPoint::Reserving);
        let expected: &[CrashPoint] = match reserves {
            true => &[
                CrashPoint::Described,
                CrashPoint::Reserving,
                CrashPoint::Reserved,
                CrashPoint::Built,
                CrashPoint::MigrationCommitted,
                CrashPoint::MigrationSynced,
                CrashPoint::MigrationFreed,
            ],
            false => &[
                CrashPoint::Described,
                CrashPoint::Built,
                CrashPoint::MigrationCommitted,
                CrashPoint::MigrationSynced,
                CrashPoint::MigrationFreed,
            ],
        };
        assert_eq!(order, expected);
    }
    assert_at(&store.raw()?, 4, 6_000)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_fresh_store_is_created_then_staged_and_finished() -> Result<()> {
    let store = TempStore::new()?;
    let trace = traced::<R4>(&store)?;
    assert_eq!(&trace[..2], [CrashPoint::Creating, CrashPoint::Created]);
    assert_eq!(items(&trace), [5, 9, 10], "{trace:?}");
    Ok(())
}

#[test]
fn an_open_with_nothing_pending_only_finishes() -> Result<()> {
    let store = store_at(4, 1_000)?;
    let trace = traced::<R4>(&store)?;
    assert_eq!(items(&trace), [10], "{trace:?}");
    Ok(())
}

/// Every kind of start, vetoed in `on_validated`, which has to find nothing written and leave every file of the store
/// and its backups as it was. The same start then opens.
#[test]
fn nothing_is_written_before_on_validated_in_any_start() -> Result<()> {
    type Start = (&'static str, fn() -> Result<TempStore>, fn(&TempStore) -> Result<()>, CrashBody);
    let starts: [Start; 9] = [
        ("a fresh store with an empty list", TempStore::new, assert_vetoed::<R0>, opening::<R0>),
        ("a fresh store with the full list", TempStore::new, assert_vetoed::<R4>, opening::<R4>),
        ("a fresh store with a pruned list", TempStore::new, assert_vetoed::<P2>, opening::<P2>),
        ("nothing pending", || store_at(4, 1_000), assert_vetoed::<R4>, opening::<R4>),
        ("one migration pending", || store_at(3, 1_000), assert_vetoed::<R4>, opening::<R4>),
        ("only a rename pending", || store_at(2, 1_000), assert_vetoed::<R3>, opening::<R3>),
        ("several pending", || store_at(1, 1_000), assert_vetoed::<R4>, opening::<R4>),
        ("several pending by a pruned list", || store_at(1, 1_000), assert_vetoed::<P1>, opening::<P1>),
        (
            "a retry of a failed start",
            || {
                let store = store_at(1, 1_000)?;
                opening::<R2Failing>(&store).err().context("the failing build ran")?;
                Ok(store)
            },
            assert_vetoed::<R2>,
            opening::<R2>,
        ),
    ];
    for (what, store, veto, open) in starts {
        let store = store()?;
        veto(&store).with_context(|| what)?;
        open(&store).with_context(|| what)?;
        assert_none(what, &store.audit()?);
    }
    Ok(())
}

#[test]
fn nothing_is_written_before_on_validated_on_a_restored_store() -> Result<()> {
    let store = store_at(2, 1_000)?;
    let restored = store.restored(&archive(1, 1))?;
    assert_vetoed::<R4>(&restored)?;
    opening::<R4>(&restored)?;
    assert_at(&restored.raw()?, 4, 1_000)
}
