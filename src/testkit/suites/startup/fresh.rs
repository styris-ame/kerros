//! Fresh stores: they start at the end of whatever list they're created with, empty, full or pruned, run nothing and take
//! no backup, are refused before anything exists when a listed migration fails the consumed-source check, and a crash
//! while creating one reopens as fresh or finishes it

use anyhow::Result;
use kerros::testkit::{CrashBody, CrashPoint, TempStore, assert_none, opening, take_trace};

use super::refusals::R2Edited;
use super::*;

/// Removes the labels without reading them, which a `Discard` says
#[derive(kerros::Migration)]
#[migration(group = contacts)]
pub struct DropLabels {
    labels: Remove<Text>,
    tags: Add<Text>,
}

impl Migration for DropLabels {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: kerros::Build::empty(),
        }
    }
}

#[derive(SpaceGroup)]
pub struct Dropped {
    pub counts: WideCounts,
    pub tags: Text,
    pub shares: Shares,
}

/// A misdeclared migration in the middle of a list, with one after it
#[derive(Schema)]
#[schema(migrations = [WidenCounts, DropLabels, AddShares])]
pub struct Misdeclared {
    pub contacts: Dropped,
}

#[derive(kerros::Migration)]
#[migration(group = contacts)]
pub struct AddShares {
    shares: Add<Shares>,
}

impl Migration for AddShares {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            shares: kerros::Build::empty(),
        }
    }
}

/// Every list ending where the history does, by name, with the open of each
const AT_THE_END: [(&str, CrashBody); 6] = [
    ("the full list", opening::<R4>),
    ("the full list locked", opening::<L4>),
    ("the list with one pruned", opening::<P1>),
    ("the list with two pruned", opening::<P2>),
    ("the list with all but the newest pruned", opening::<P3>),
    ("the list pruned to a draft", opening::<PrunedToADraft>),
];

/// Checks the fresh `store` was created at the end of its list, as `last` says, with every space it declares and no row,
/// no archive, and that every list ending where it does opens it with nothing pending
fn assert_created_at_the_end(store: &TempStore, last: Option<(u128, String, u64)>, ends: &[(&str, CrashBody)]) -> Result<()> {
    let raw = store.raw()?;
    assert_eq!(super::last(&raw)?, last, "the fresh store's last migration");
    assert!(raw.meta()?.spaces.keys().all(|space| raw.space_rows(space).is_ok_and(|rows| rows.is_empty())));
    assert_none("the audit of the fresh store", &raw.audit()?);
    drop(raw);
    assert_eq!(store.archives()?, Vec::<String>::new(), "a fresh store has nothing to back up");
    for (what, open) in ends {
        take_trace();
        open(store)?;
        let trace = take_trace();
        assert!(!trace.contains(&CrashPoint::Described), "{what} runs nothing on the fresh store: {trace:?}");
        assert_eq!(store.archives()?, Vec::<String>::new(), "{what} takes no backup");
    }
    Ok(())
}

#[test]
fn a_fresh_store_with_an_empty_list_records_no_migration() -> Result<()> {
    let store = TempStore::new()?;
    opening::<R0>(&store)?;
    assert_created_at_the_end(&store, None, &[("the empty list", opening::<R0>)])?;
    let store = TempStore::new()?;
    opening::<Unlisted>(&store)?;
    assert_created_at_the_end(&store, None, &[("every migration pruned", opening::<Unlisted>)])
}

#[test]
fn a_fresh_store_starts_at_the_end_of_any_list_full_or_pruned_and_runs_nothing() -> Result<()> {
    for (what, open) in AT_THE_END {
        let store = TempStore::new()?;
        take_trace();
        open(&store)?;
        let trace = take_trace();
        assert!(!trace.contains(&CrashPoint::Described), "{what}: a fresh store runs nothing: {trace:?}");
        assert!(!trace.contains(&CrashPoint::BackedUp), "{what}: a fresh store takes no backup");
        println!("{what}: a fresh store's open reaches {trace:?}");
        assert_created_at_the_end(&store, last_at(4, 0), &AT_THE_END)?;
    }
    Ok(())
}

#[test]
fn a_fresh_store_is_refused_before_anything_exists_when_a_listed_migration_drops_rows_unread() -> Result<()> {
    let message = "migration `DropLabels` removes `contacts/labels`, but no builder reads its rows. If a builder reads them \
                   by key, add `.consuming(&old.labels)` to it. Use `Discard` if they're meant to be dropped.";
    let store = TempStore::new()?;
    let error = opening::<Misdeclared>(&store).err().map(|error| format!("{error:#}"));
    assert_eq!(error.as_deref(), Some(message));
    assert_eq!(store.raw()?.keyspaces(), Vec::<String>::new(), "not even `meta` was made");
    let store = store_at(1, 1_000)?;
    assert_refused(&store, opening::<Misdeclared>, message)
}

#[test]
fn a_store_created_with_an_unlocked_migration_edited_since_is_refused_naming_it() -> Result<()> {
    let store = TempStore::new()?;
    opening::<R2>(&store)?;
    assert_eq!(last(&store.raw()?)?, last_at(2, 0));
    assert_refused(&store, opening::<R2Edited>, &edited("SplitLabels", "`WidenCounts`"))?;
    opening::<R2>(&store)?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

/// A crash between writing a fresh store's `meta` and syncing it loses the write, which leaves `meta` empty or not there
/// at all, and either opens as fresh. One once it's synced leaves the store created without its spaces, which the next
/// open stages, with nothing to run or back up.
#[test]
fn a_crash_while_creating_a_fresh_store_reopens_as_fresh_or_finishes_it() -> Result<()> {
    for (point, times) in [(CrashPoint::Creating, 1), (CrashPoint::Creating, 2), (CrashPoint::Created, 1)] {
        let store = TempStore::new()?;
        for _ in 0..times {
            store.crash(opening::<R4>, point, 1)?;
            let raw = store.raw()?;
            let meta = raw.rows("meta")?;
            match point {
                CrashPoint::Creating => assert!(meta.is_empty(), "{point:?}: `meta` holds {meta:?}"),
                _ => assert_eq!(last(&raw)?, last_at(4, 0), "{point:?}: the creation is synced"),
            }
            let others: Vec<String> = raw.keyspaces().into_iter().filter(|keyspace| keyspace != "meta").collect();
            assert_eq!(others, Vec::<String>::new(), "{point:?}: no space exists yet");
        }
        take_trace();
        opening::<R4>(&store)?;
        let trace = take_trace();
        assert_eq!(trace.contains(&CrashPoint::Created), point == CrashPoint::Creating, "{point:?}: created again: {trace:?}");
        assert_created_at_the_end(&store, last_at(4, 0), &AT_THE_END)?;
    }
    Ok(())
}
