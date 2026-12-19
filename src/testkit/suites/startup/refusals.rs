//! 4.6, item 2: every history that disagrees with the store is refused with its message, leaving every file of the
//! store and its backups as it was, and the store opens with its own release afterwards

use anyhow::Result;
use kerros::testkit::{CrashBody, TempStore, assert_none, opening};

use super::*;

mod edits {
    use super::*;

    /// `SplitLabels` edited after a dev store ran it, its flags now counts
    #[derive(kerros::Migration)]
    #[migration(group = contacts)]
    pub struct SplitLabels {
        labels: Remove<Text>,
        tags: Add<Text>,
        flags: Add<RkyvSpace<u32, u8>>,
    }

    impl Migration for SplitLabels {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: old.labels.map(|_, label| Ok(label)),
                flags: old.labels.map(|_, label| Ok(u8::try_from(label.len().min(255))?)),
            }
        }
    }

    /// `RenameTags` edited after a dev store ran it, renaming to another name
    #[derive(kerros::Migration)]
    #[migration(group = contacts)]
    pub struct RenameTags {
        #[migration(to = "subjects")]
        tags: Rename<Text>,
    }

    /// A draft inserted before `SplitLabels` after a dev store ran it
    #[derive(kerros::Migration)]
    #[migration(group = contacts)]
    pub struct AddNotes {
        notes: Add<Text>,
    }

    impl Migration for AddNotes {
        fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                notes: kerros::Build::empty(),
            }
        }
    }

    /// Another branch's second migration, which split the labels another way
    #[derive(kerros::Migration)]
    #[migration(group = contacts)]
    pub struct OtherSplit {
        labels: Remove<Text>,
        tags: Add<Text>,
    }

    impl Migration for OtherSplit {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: old.labels.map(|_, label| Ok(label.to_uppercase())),
            }
        }
    }
}

#[derive(SpaceGroup)]
pub struct EditedState2 {
    pub counts: WideCounts,
    pub tags: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: RkyvSpace<u32, u8>,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, edits::SplitLabels])]
pub struct R2Edited {
    pub contacts: EditedState2,
}

#[derive(SpaceGroup)]
pub struct EditedState3 {
    pub counts: WideCounts,
    pub topics: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: RkyvSpace<u32, u8>,
}

/// `SplitLabels` edited after a store ran `RenameTags` after it
#[derive(Schema)]
#[schema(migrations = [WidenCounts, edits::SplitLabels, RenameTags])]
pub struct R3EditedEarlier {
    pub contacts: EditedState3,
}

#[derive(SpaceGroup)]
pub struct RenamedOtherwise {
    pub counts: WideCounts,
    pub subjects: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: Flags,
}

/// The first two locked by a release, and the draft after them edited since
#[derive(Schema)]
#[schema(migrations = [locked::WidenCounts, locked::SplitLabels, edits::RenameTags])]
pub struct R3Released {
    pub contacts: RenamedOtherwise,
}

#[derive(SpaceGroup)]
pub struct InsertedState {
    pub counts: WideCounts,
    pub tags: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: Flags,
    pub notes: Text,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, edits::AddNotes, SplitLabels])]
pub struct R2Inserted {
    pub contacts: InsertedState,
}

#[derive(SpaceGroup)]
pub struct BranchState {
    pub counts: WideCounts,
    pub tags: Text,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, edits::OtherSplit])]
pub struct Branch {
    pub contacts: BranchState,
}

/// Opens `store` with `open`, which has to be refused with `message`, leaving every file as it was, then with `own`,
/// the release the store was last opened with, which has to open it as it was
fn refused(store: &TempStore, open: CrashBody, message: &str, own: CrashBody) -> Result<()> {
    assert_refused(store, open, message)?;
    own(store)?;
    assert_none("the audit after the store's own release opened it", &store.audit()?);
    Ok(())
}

#[test]
fn a_store_from_a_newer_build_is_refused_untouched() -> Result<()> {
    let store = store_at(4, 1_000)?;
    refused(&store, opening::<R3>, &disagrees("TopicShares", "WidenCounts"), opening::<R4>)?;
    refused(&store, opening::<R1>, &disagrees("TopicShares", "WidenCounts"), opening::<R4>)?;
    let store = store_at(2, 1_000)?;
    refused(&store, opening::<R1>, &disagrees("SplitLabels", "WidenCounts"), opening::<R2>)?;
    assert_at(&store.raw()?, 2, 1_000)
}

#[test]
fn a_store_too_old_for_a_pruned_list_is_refused_untouched() -> Result<()> {
    let store = store_at(0, 1_000)?;
    refused(&store, opening::<P1>, &too_old("SplitLabels"), opening::<R0>)?;
    refused(&store, opening::<P3>, &too_old("TopicShares"), opening::<R0>)?;
    let store = store_at(1, 1_000)?;
    refused(&store, opening::<P2>, &disagrees("WidenCounts", "RenameTags"), opening::<R1>)?;
    refused(&store, opening::<PrunedToADraft>, &disagrees("WidenCounts", "RenameTags"), opening::<R1>)?;
    let store = store_at(2, 1_000)?;
    refused(&store, opening::<P3>, &disagrees("SplitLabels", "TopicShares"), opening::<R2>)?;
    assert_at(&store.raw()?, 2, 1_000)
}

#[test]
fn another_branchs_history_is_refused_untouched_both_ways() -> Result<()> {
    let store = seeded(1_000)?;
    opening::<Branch>(&store)?;
    refused(&store, opening::<R2>, &disagrees("OtherSplit", "WidenCounts"), opening::<Branch>)?;
    refused(&store, opening::<R4>, &disagrees("OtherSplit", "WidenCounts"), opening::<Branch>)?;
    let store = store_at(2, 1_000)?;
    refused(&store, opening::<Branch>, &disagrees("SplitLabels", "WidenCounts"), opening::<R2>)
}

#[test]
fn an_unlocked_migration_edited_after_it_ran_is_refused_naming_it() -> Result<()> {
    let store = store_at(2, 1_000)?;
    refused(&store, opening::<R2Edited>, &edited("SplitLabels", "`WidenCounts`"), opening::<R2>)?;
    assert_at(&store.raw()?, 2, 1_000)
}

/// Each migration's identity covers every one before it, so an edit to an earlier draft changes the identity of the
/// store's last migration too. The refusal names the drafts before it, since any of them may be the one edited.
#[test]
fn regression_an_edit_to_an_earlier_draft_is_refused_naming_every_draft_it_could_be() -> Result<()> {
    let store = store_at(3, 1_000)?;
    let message = edited("RenameTags", "`WidenCounts` and `SplitLabels`");
    refused(&store, opening::<R3EditedEarlier>, &message, opening::<R3>)
}

#[test]
fn an_edited_draft_after_locked_migrations_is_refused_naming_it_alone() -> Result<()> {
    let store = store_at(3, 1_000)?;
    refused(&store, opening::<R3Released>, &edited("RenameTags", ""), opening::<R3>)
}

#[test]
fn an_unlocked_migration_inserted_before_one_that_ran_is_refused() -> Result<()> {
    let store = store_at(2, 1_000)?;
    let message = edited("SplitLabels", "`WidenCounts` and `AddNotes`");
    refused(&store, opening::<R2Inserted>, &message, opening::<R2>)?;
    let store = store_at(1, 1_000)?;
    opening::<R2Inserted>(&store)?;
    assert_none("inserted before one that hasn't run, it runs", &store.audit()?);
    Ok(())
}

#[test]
fn an_unlocked_migration_removed_after_it_ran_is_refused_untouched() -> Result<()> {
    let store = store_at(3, 1_000)?;
    refused(&store, opening::<R2>, &disagrees("RenameTags", "WidenCounts"), opening::<R3>)?;
    assert_at(&store.raw()?, 3, 1_000)
}

#[test]
fn an_empty_list_is_refused_by_a_store_that_ran_migrations() -> Result<()> {
    let store = store_at(2, 1_000)?;
    refused(&store, opening::<Unlisted>, &unlisted("SplitLabels"), opening::<R2>)?;
    let store = store_at(4, 1_000)?;
    refused(&store, opening::<Unlisted>, &unlisted("TopicShares"), opening::<R4>)?;
    refused(&store, opening::<R0>, &unlisted("TopicShares"), opening::<R4>)
}

#[test]
fn an_app_that_never_had_a_migration_opens_with_an_empty_list() -> Result<()> {
    let store = store_at(0, 1_000)?;
    opening::<R0>(&store)?;
    let raw = store.raw()?;
    assert_eq!(last(&raw)?, None);
    assert_at(&raw, 0, 1_000)?;
    assert_none("the audit", &raw.audit()?);
    Ok(())
}
