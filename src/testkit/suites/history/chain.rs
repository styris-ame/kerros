//! Migration identities and the chain of locked migrations: identical declarations told apart, locking that keeps every
//! identity, pruning from the start, and what the schema reports for the lock tool
//!
//! The locked fixtures use the testkit's const-path locks, so they go through the real lock parsing and checks.

use kerros::__private::migrateable::fold_hashes;
use kerros::{Change, Discard, MigrationDecl, RkyvSpace, Schema, SpaceGroup};

/// Every migration below, written twice: unlocked, as they're being written, and locked, as `migrateable lock` would
/// leave them, each after the one listed before it
macro_rules! history {
    ($(#[$lock:meta])* ; $(#[$lock2:meta])* ; $(#[$lock3:meta])* ; $(#[$lock4:meta])*) => {
        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$lock])*
        pub struct WidenCounts {
            #[migration(via = From)]
            counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        }

        /// A fix-up of the counts
        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$lock2])*
        pub struct FixCounts {
            counts: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, u64>>,
        }

        impl kerros::Migration for FixCounts {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    counts: old.counts.map(|_, count| Ok(count.min(1_000))),
                }
            }
        }

        /// The same fix-up again, declared exactly as [`FixCounts`] is
        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$lock3])*
        pub struct FixCountsAgain {
            counts: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, u64>>,
        }

        impl kerros::Migration for FixCountsAgain {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    counts: old.counts.map(|_, count| Ok(count.min(100))),
                }
            }
        }

        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$lock4])*
        pub struct DropNotes {
            notes: Discard<RkyvSpace<u32, String>>,
        }
    };
}

mod drafts {
    use super::*;

    history!(;;;);
}

mod locked {
    use kerros::testkit::{DeclarationHash, Identity};

    use super::*;

    history!(
        #[locked(hash = WidenCounts::DECLARATION_HASH, after = none)];
        #[locked(hash = FixCounts::DECLARATION_HASH, after = WidenCounts::IDENTITY)];
        #[locked(hash = FixCountsAgain::DECLARATION_HASH, after = FixCounts::IDENTITY)];
        #[locked(hash = DropNotes::DECLARATION_HASH, after = FixCountsAgain::IDENTITY)]
    );
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub counts: RkyvSpace<u32, u64>,
}

#[derive(Schema)]
#[schema(migrations = [drafts::WidenCounts, drafts::FixCounts, drafts::FixCountsAgain, drafts::DropNotes])]
pub struct Drafts {
    pub contacts: ContactSpaces,
}

#[derive(Schema)]
#[schema(migrations = [locked::WidenCounts, locked::FixCounts, locked::FixCountsAgain, locked::DropNotes])]
pub struct Locked {
    pub contacts: ContactSpaces,
}

/// Locked as far as the release before, with two migrations written since
#[derive(Schema)]
#[schema(migrations = [locked::WidenCounts, locked::FixCounts, drafts::FixCountsAgain, drafts::DropNotes])]
pub struct Released {
    pub contacts: ContactSpaces,
}

/// The oldest locked migration pruned
#[derive(Schema)]
#[schema(migrations = [locked::FixCounts, locked::FixCountsAgain, locked::DropNotes])]
pub struct Pruned {
    pub contacts: ContactSpaces,
}

/// All but the newest pruned, which is still being written after the last one pruned
#[derive(Schema)]
#[schema(migrations = [locked::FixCountsAgain, drafts::DropNotes])]
pub struct PrunedToADraft {
    pub contacts: ContactSpaces,
}

/// Each migration's identity, as the list runs them
fn identities(migrations: &[MigrationDecl]) -> Vec<u128> {
    let mut identity = None;
    migrations
        .iter()
        .map(|migration| {
            let next = migration.identity(identity);
            identity = Some(next);
            next
        })
        .collect()
}

#[test]
fn identical_declarations_get_distinct_identities() {
    let [_, fix, again, _] = Drafts::MIGRATIONS else {
        panic!("four migrations");
    };
    assert_eq!(fix.hash, again.hash, "the two fix-ups declare the same");
    assert_eq!(fix.ops, again.ops);
    let identities = identities(Drafts::MIGRATIONS);
    assert_ne!(identities[1], identities[2], "the second fix-up is another migration");
    for (index, identity) in identities.iter().enumerate() {
        assert_eq!(identities.iter().filter(|other| *other == identity).count(), 1, "identity {index} is taken twice");
    }
}

#[test]
fn an_identity_folds_the_declaration_hash_with_the_one_before() {
    let hashes: Vec<u128> = Drafts::MIGRATIONS.iter().map(|migration| migration.hash).collect();
    let identities = identities(Drafts::MIGRATIONS);
    assert_eq!(identities[0], hashes[0], "the first migration ever written comes after nothing");
    for index in 1..identities.len() {
        assert_eq!(identities[index], fold_hashes(hashes[index], &[identities[index - 1]]));
    }
}

#[test]
fn locking_never_changes_an_identity() {
    let drafts = identities(Drafts::MIGRATIONS);
    assert_eq!(identities(Locked::MIGRATIONS), drafts, "locking all of them");
    assert_eq!(identities(Released::MIGRATIONS), drafts, "locking the oldest, with drafts after them");
    for (draft, locked) in Drafts::MIGRATIONS.iter().zip(Locked::MIGRATIONS) {
        assert_eq!(draft.hash, locked.hash, "a lock is the declaration hash");
    }
    // A locked migration's identity is its lock's alone, so it's the same whatever comes before it
    for (index, migration) in Locked::MIGRATIONS.iter().enumerate() {
        assert_eq!(migration.identity(None), drafts[index]);
        assert_eq!(migration.identity(Some(0xdead)), drafts[index]);
    }
}

#[test]
fn pruning_keeps_every_identity_that_is_left() {
    let full = identities(Locked::MIGRATIONS);
    assert_eq!(identities(Pruned::MIGRATIONS), full[1..]);
    assert_eq!(identities(PrunedToADraft::MIGRATIONS), full[2..], "a draft after the pruned ones comes after its lock");
    assert_eq!(Pruned::STATES, &Locked::STATES[1..]);
    assert_eq!(PrunedToADraft::STATES, &Locked::STATES[2..]);
}

/// What `#[derive(Schema)]` reports to `migrateable lock` for each migration: the identity of the one listed before
/// an unlocked migration, `Some(None)` for one listed first, and nothing for one already locked
#[test]
fn the_schema_reports_each_draft_after_the_one_listed_before_it() {
    let predecessors = |migrations: &[MigrationDecl]| -> Vec<Option<Option<u128>>> {
        (0..migrations.len()).map(|index| kerros::__private::predecessor(None, migrations, index)).collect()
    };
    let drafts = identities(Drafts::MIGRATIONS);
    assert_eq!(
        predecessors(Drafts::MIGRATIONS),
        [Some(None), Some(Some(drafts[0])), Some(Some(drafts[1])), Some(Some(drafts[2]))]
    );
    assert_eq!(predecessors(Locked::MIGRATIONS), [None; 4]);
    assert_eq!(predecessors(Released::MIGRATIONS), [None, None, Some(Some(drafts[1])), Some(Some(drafts[2]))]);
    assert_eq!(predecessors(PrunedToADraft::MIGRATIONS), [None, Some(Some(drafts[2]))]);

    // What the lock tool writes is what the const-path locks name
    for (index, migration) in Locked::MIGRATIONS.iter().enumerate() {
        let kerros::Lock::Locked {
            hash,
            after,
        } = migration.lock
        else {
            panic!("{} is locked", migration.name);
        };
        assert_eq!(hash, Drafts::MIGRATIONS[index].hash);
        assert_eq!(Some(after), predecessors(Drafts::MIGRATIONS)[index]);
    }
}
