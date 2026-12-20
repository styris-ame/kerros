//! Startup: 4.6's items in order, every refusal of a history, fresh stores, leftovers, several pending migrations, backups and pruning
//!
//! One history runs through every test, written twice, as drafts and locked: `WidenCounts` changes a type, `SplitLabels`
//! splits a space into a shared and a dedicated one, `RenameTags` only renames, and `TopicShares` reads what the two
//! before it made, eagerly in its build's body too. A store at each position is opened with every list, full, pruned
//! and edited, and checked against a reference worked out in plain Rust.

#![allow(dead_code, reason = "a schema a test only opens a store with is never read")]

mod backups;
mod fresh;
mod leftovers;
mod order;
mod pending;
mod pruning;
mod refusals;
mod seeding;

use std::cell::RefCell;

use anyhow::{Result, bail};
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::migrate::seed;
use kerros::testkit::{CrashBody, Raw, TempStore, opening};
use kerros::{
    Add, Change, Database, Frozen, Migration, MigrationDecl, MigrationSpaces, NoTx, Read, Remove, Rename, RkyvSpace, Schema,
    SpaceGroup,
};

pub type Counts = RkyvSpace<u32, u32>;
pub type WideCounts = RkyvSpace<u32, u64>;
pub type Text = RkyvSpace<u32, String>;
pub type Flags = RkyvSpace<u32, bool>;
pub type Shares = RkyvSpace<u32, u64>;

thread_local! {
    /// What `TopicShares`' build read in its body each time it ran on this thread: how many topics, and their length
    static READS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

/// What `TopicShares`' build read in its body on this thread since the last call: each time, how many topics and their
/// length in all
pub fn take_reads() -> Vec<(u64, u64)> {
    READS.take()
}

/// Reads every topic, as a build loading a small table once would, and logs what it read
fn total_length(topics: &Frozen<Text>) -> Result<u64> {
    let (mut rows, mut total) = (0, 0);
    for row in topics.iter(&NoTx) {
        let (_, topic) = row?;
        rows += 1;
        total += topic.deserialize()?.len() as u64;
    }
    READS.with_borrow_mut(|reads| reads.push((rows, total)));
    Ok(total)
}

/// A topic's share of every topic's length, in millionths
fn share(length: u64, total: u64) -> u64 {
    length * 1_000_000 / total.max(1)
}

/// Whether a label is long enough to be flagged
fn flagged(label: &str) -> bool {
    label.len() > 12
}

/// The history, written once per set of locks
macro_rules! history {
    ($(#[$widen:meta])* ; $(#[$split:meta])* ; $(#[$rename:meta])* ; $(#[$shares:meta])*) => {
        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$widen])*
        pub struct WidenCounts {
            #[migration(via = From)]
            counts: Change<Counts, WideCounts>,
        }

        /// The labels split into the tags, and a flag of each in a tree of its own
        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$split])*
        pub struct SplitLabels {
            labels: Remove<Text>,
            tags: Add<Text>,
            flags: Add<Flags>,
        }

        impl Migration for SplitLabels {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    tags: old.labels.map(|_, label| Ok(label)),
                    flags: old.labels.map(|_, label| Ok(flagged(&label))),
                }
            }
        }

        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$rename])*
        pub struct RenameTags {
            #[migration(to = "topics")]
            tags: Rename<Text>,
        }

        /// Each topic's share of every topic's length, which the build reads once in its body
        #[derive(kerros::Migration)]
        #[migration(group = contacts)]
        $(#[$shares])*
        pub struct TopicShares {
            topics: Read<Text>,
            shares: Add<Shares>,
        }

        impl Migration for TopicShares {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                let total = total_length(&old.topics).map_err(|error| format!("{error:#}"));
                Self::New {
                    shares: old.topics.map(move |_, topic| Ok(share(topic.len() as u64, total.clone().map_err(anyhow::Error::msg)?))),
                }
            }
        }
    };
}

pub mod drafts {
    use super::*;

    history!(;;;);
}

pub mod locked {
    use kerros::testkit::{DeclarationHash, Identity};

    use super::*;

    history!(
        #[locked(hash = WidenCounts::DECLARATION_HASH, after = none)];
        #[locked(hash = SplitLabels::DECLARATION_HASH, after = WidenCounts::IDENTITY)];
        #[locked(hash = RenameTags::DECLARATION_HASH, after = SplitLabels::IDENTITY)];
        #[locked(hash = TopicShares::DECLARATION_HASH, after = RenameTags::IDENTITY)]
    );
}

use drafts::{RenameTags, SplitLabels, TopicShares, WidenCounts};

#[derive(SpaceGroup)]
pub struct State0 {
    pub counts: Counts,
    pub labels: Text,
}

#[derive(SpaceGroup)]
pub struct State1 {
    pub counts: WideCounts,
    pub labels: Text,
}

#[derive(SpaceGroup)]
pub struct State2 {
    pub counts: WideCounts,
    pub tags: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: Flags,
}

#[derive(SpaceGroup)]
pub struct State3 {
    pub counts: WideCounts,
    pub topics: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: Flags,
}

#[derive(SpaceGroup)]
pub struct State4 {
    pub counts: WideCounts,
    pub topics: Text,
    #[space(options = kerros::testkit::world::dedicated())]
    pub flags: Flags,
    pub shares: Shares,
}

/// The app before it had any migration
#[derive(Schema)]
pub struct R0 {
    pub contacts: State0,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts])]
pub struct R1 {
    pub contacts: State1,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, SplitLabels])]
pub struct R2 {
    pub contacts: State2,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, SplitLabels, RenameTags])]
pub struct R3 {
    pub contacts: State3,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, SplitLabels, RenameTags, TopicShares])]
pub struct R4 {
    pub contacts: State4,
}

/// Every migration locked, none pruned
#[derive(Schema)]
#[schema(migrations = [locked::WidenCounts, locked::SplitLabels, locked::RenameTags, locked::TopicShares])]
pub struct L4 {
    pub contacts: State4,
}

/// `WidenCounts` pruned
#[derive(Schema)]
#[schema(migrations = [locked::SplitLabels, locked::RenameTags, locked::TopicShares])]
pub struct P1 {
    pub contacts: State4,
}

/// `WidenCounts` and `SplitLabels` pruned
#[derive(Schema)]
#[schema(migrations = [locked::RenameTags, locked::TopicShares])]
pub struct P2 {
    pub contacts: State4,
}

/// All but the newest pruned
#[derive(Schema)]
#[schema(migrations = [locked::TopicShares])]
pub struct P3 {
    pub contacts: State4,
}

/// Pruned as far as [`P2`], with the newest still a draft after the last one locked
#[derive(Schema)]
#[schema(migrations = [locked::RenameTags, drafts::TopicShares])]
pub struct PrunedToADraft {
    pub contacts: State4,
}

/// Every migration pruned, the newest included, which a store that ran any refuses
#[derive(Schema)]
pub struct Unlisted {
    pub contacts: State4,
}

/// The names of the history's migrations, by the position a store that ran them is at
pub const NAMES: [&str; 5] = ["", "WidenCounts", "SplitLabels", "RenameTags", "TopicShares"];

/// The history's declarations, in order
pub fn declarations() -> [MigrationDecl; 4] {
    [WidenCounts::DECLARATION, SplitLabels::DECLARATION, RenameTags::DECLARATION, TopicShares::DECLARATION]
}

/// The identity a store records once it ran the history as far as `position`, or none at position 0
pub fn identity(position: usize) -> Option<u128> {
    declarations()[..position].iter().fold(None, |before, migration| Some(migration.identity(before)))
}

/// The store's last migration as `(identity, name, count)`
pub fn last(raw: &Raw) -> Result<Option<(u128, String, u64)>> {
    Ok(raw.meta()?.last_migration.map(|last| (last.identity, last.name, last.count)))
}

/// What a store that ran the history to `position` records as its last migration after running `count` in all
pub fn last_at(position: usize, count: u64) -> Option<(u128, String, u64)> {
    identity(position).map(|identity| (identity, NAMES[position].to_owned(), count))
}

/// The opens of the history's releases, by the position each leaves a store at
pub const RELEASES: [CrashBody; 5] = [opening::<R0>, opening::<R1>, opening::<R2>, opening::<R3>, opening::<R4>];

/// The labels the store starts with
pub fn labels(count: u32) -> Vec<(u32, String)> {
    (0..count).map(|id| (id, format!("label {id} {}", "x".repeat((id % 13) as usize)))).collect()
}

pub fn counts(count: u32) -> Vec<(u32, u32)> {
    (0..count).map(|id| (id, id * 3)).collect()
}

/// A store at position 0 holding `count` rows in each space, closed
pub fn seeded(count: u32) -> Result<TempStore> {
    let store = TempStore::new()?;
    store.with::<R0, _>(|database| {
        seed(database, &database.contacts.counts, counts(count))?;
        seed(database, &database.contacts.labels, labels(count)).map(drop)
    })?;
    Ok(store)
}

/// A store holding `count` rows in each space, run as far as `position` in one start, closed
pub fn store_at(position: usize, count: u32) -> Result<TempStore> {
    let store = seeded(count)?;
    if position > 0 {
        RELEASES[position](&store)?;
    }
    Ok(store)
}

/// Checks a store seeded with `count` rows holds exactly what the history leaves at `position`, and nothing else
pub fn assert_at(raw: &Raw, position: usize, count: u32) -> Result<()> {
    let spaces: Vec<String> = raw.meta()?.spaces.into_keys().collect();
    let expected: &[&str] = match position {
        0 => &["contacts/counts", "contacts/labels"],
        1 => &["contacts/counts", "contacts/labels"],
        2 => &["contacts/counts", "contacts/flags", "contacts/tags"],
        3 => &["contacts/counts", "contacts/flags", "contacts/topics"],
        _ => &["contacts/counts", "contacts/flags", "contacts/shares", "contacts/topics"],
    };
    assert_eq!(spaces, expected, "the spaces at position {position}");
    match position {
        0 => raw.assert_rows::<Counts>("contacts/counts", counts(count))?,
        _ => raw.assert_rows::<WideCounts>("contacts/counts", counts(count).into_iter().map(|(id, n)| (id, u64::from(n))))?,
    }
    let labels = labels(count);
    let text = match position {
        0 | 1 => "contacts/labels",
        2 => "contacts/tags",
        _ => "contacts/topics",
    };
    raw.assert_rows::<Text>(text, labels.clone())?;
    if position >= 2 {
        raw.assert_rows::<Flags>("contacts/flags", labels.iter().map(|(id, label)| (*id, flagged(label))))?;
        let flags = &raw.meta()?.spaces["contacts/flags"];
        assert_ne!(flags.tree, "shared", "the flags live in a tree of their own");
    }
    if position >= 4 {
        let total: u64 = labels.iter().map(|(_, label)| label.len() as u64).sum();
        raw.assert_rows::<Shares>("contacts/shares", labels.iter().map(|(id, label)| (*id, share(label.len() as u64, total))))?;
    }
    Ok(())
}

/// The general refusal of a store whose last migration is `last`, opened with a list starting with `first`
pub fn disagrees(last: &str, first: &str) -> String {
    format!(
        "This store's last migration is `{last}`, which isn't in this build's list, and isn't the one the list's first \
         migration, `{first}`, comes after. The store is older than the oldest migration this build has (open it with an \
         older release first), or it ran migrations this build doesn't have (a newer build, another branch, or an \
         unlocked migration edited since it ran)."
    )
}

/// The refusal of a store whose last migration is an unlocked listed one by the name `name`, edited since, as are the
/// unlocked migrations listed before it, `before`, shown as the message lists them
pub fn edited(name: &str, before: &str) -> String {
    let changed = match before {
        "" => format!("`{name}` changed since this store recorded it. It's unlocked, so it may have been edited."),
        before => format!(
            "`{name}`, or an unlocked migration before it ({before}), changed since this store recorded it. They're \
             unlocked, so they may have been edited."
        ),
    };
    format!(
        "{changed} Restore the store's pre-migration backup, or delete a dev store created with it already listed, which \
         has none."
    )
}

/// The refusal of a store that ran migrations, opened with a list of none
pub fn unlisted(last: &str) -> String {
    format!(
        "This build lists no migrations, but the store has run `{last}`. Prune with `migrateable prune`, which keeps \
         where the list starts in the schema's `after`, or keep at least the newest migration."
    )
}

/// The refusal of a store that ran no migrations, opened with a list whose first, `first`, comes after one pruned
pub fn too_old(first: &str) -> String {
    format!(
        "This store has run no migrations, but this build's list starts after migrations it no longer has: its first, \
         `{first}`, comes after one that was pruned. The store is older than the oldest migration this build has, so open \
         it with an older release first."
    )
}

/// `names` in the order [`TempStore::archives`] lists them, where a suffix sorts before the extension
pub fn sorted<const N: usize>(names: [String; N]) -> Vec<String> {
    let mut names = names.to_vec();
    names.sort();
    names
}

/// The pre-migration archive numbered `number`, one past the count of the store it holds, as its `copy`th landing under
/// that number names it
pub fn archive(number: u64, copy: u32) -> String {
    match copy {
        1 => format!("pre-migration-{number}.tar.zst"),
        copy => format!("pre-migration-{number}-{copy}.tar.zst"),
    }
}

/// Fails unless `open` of `store` is refused with exactly `message`, leaving every file of it and its backups as it was
pub fn assert_refused(store: &TempStore, open: CrashBody, message: &str) -> Result<()> {
    let refused = store.refused(|| open(store))?;
    assert_eq!(refused, message);
    Ok(())
}

/// Opens `store` with `open`, vetoing it in `on_validated` after checking nothing was written and no step of the open
/// was reached, and checks every file of the store and its backups is as it was
pub fn assert_vetoed<S: Schema>(store: &TempStore) -> Result<()> {
    let fresh = !store.path().exists();
    let veto = || -> Result<()> {
        let reached = kerros::testkit::take_trace();
        anyhow::ensure!(reached.is_empty(), "the open reached {reached:?} before `on_validated`");
        bail!("vetoed")
    };
    if fresh {
        kerros::testkit::take_trace();
        let error = Database::<S>::open_with(store.config(), veto).err().map(|error| format!("{error:#}"));
        assert_eq!(error.as_deref(), Some("vetoed"));
        assert_eq!(store.raw()?.keyspaces(), Vec::<String>::new(), "a vetoed fresh store has no keyspace, not even `meta`");
        return Ok(());
    }
    let refused = store.refused(|| {
        kerros::testkit::take_trace();
        Database::<S>::open_with(store.config(), veto).map(drop)
    })?;
    assert_eq!(refused, "vetoed");
    Ok(())
}
