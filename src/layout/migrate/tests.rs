//! Every migration-shaped pattern run on a real store, the checks a migration makes before it writes anything, and each
//! point a crash or a failure can stop one at

#![allow(dead_code, reason = "a schema a test only migrates to or from is never read")]
#![allow(clippy::type_complexity, reason = "the spaces' types are written out, as an app's migrations write them")]

use std::path::Path;

use anyhow::Result;
use fjall::OptimisticWriteTx;

use super::Run;
use crate::crash::{CRASH_AT, CrashPoint as Step};
use crate::history::predecessor;
use crate::layout::Layout;
use crate::meta::SpaceEntry;
use crate::migration::{BuildKey, BuildSpace};
use crate::prelude::*;
use crate::{Database, DatabaseConfig, Migration, NoTx, Schema};

/// Opens the store at `dir` as `S`, and writes what `write` does in one transaction
fn write<S: Schema>(dir: &Path, write: impl FnOnce(&S, &mut OptimisticWriteTx) -> Result<()>) -> Result<()> {
    let database = Database::<S>::open(DatabaseConfig::new(dir))?;
    let mut tx = database.write_tx()?;
    write(&database, &mut tx)?;
    tx.commit()??;
    Ok(())
}

/// Opens the store at `dir` as `S`, and reads it with `read`
fn read<S: Schema, T>(dir: &Path, read: impl FnOnce(&S) -> Result<T>) -> Result<T> {
    let database = Database::<S>::open(DatabaseConfig::new(dir))?;
    read(&database)
}

/// The store's layout at `dir`, read and nothing more
fn layout(dir: &Path) -> Result<(fjall::OptimisticTxDatabase, Layout)> {
    let config = DatabaseConfig::new(dir);
    let database = config.open_at(dir, false)?;
    let layout = Layout::open(&database, dir, config.shared_memtable_size)?;
    Ok((database, layout))
}

/// Runs `M` from `S`'s list on the store at `dir` as an open will: a migration that didn't commit is thrown away first,
/// and `M` runs unless it's the store's last
fn migrate<S: Schema, M: Migration>(dir: &Path) -> Result<()> {
    let (_database, mut layout) = layout(dir)?;
    layout.clean_up_migration()?;
    let index = S::MIGRATIONS.iter().position(|listed| listed.path == M::DECLARATION.path).expect("`S` lists `M`");
    let identity = M::DECLARATION.identity(predecessor(S::AFTER, S::MIGRATIONS, index).flatten());
    if layout.meta.last_migration().is_some_and(|last| last.identity == identity) {
        return Ok(());
    }
    layout.run_migration::<M>(&Run {
        identity,
        place: (1, 1),
        placement: &S::placement,
    })
}

/// The error of a migration that stops as if the process died at `step`
fn crash<S: Schema, M: Migration>(dir: &Path, step: Step) {
    CRASH_AT.set(Some(step));
    let run = migrate::<S, M>(dir);
    CRASH_AT.set(None);
    assert_eq!(format!("{:#}", run.expect_err("the migration stops")), format!("Crashed at {step:?}"));
}

/// Every row of `space`, decoded as a builder takes them
fn rows<S: BuildSpace>(space: &S) -> Result<Vec<(S::Key, S::Owned)>> {
    let raw = space.raw();
    raw.scan(&NoTx, &[])
        .map(|guard| {
            let (key, value) = guard.into_inner()?;
            Ok((S::Key::owned_key(raw.body(&key))?, S::owned_value(value)?))
        })
        .collect()
}

/// The store's entry for the space `name`
fn entry(dir: &Path, name: &str) -> Result<Option<SpaceEntry>> {
    Ok(layout(dir)?.1.meta.entry(name).cloned())
}

/// The error a migration fails with, shown whole
fn failure<S: Schema, M: Migration>(dir: &Path) -> String {
    format!("{:#}", migrate::<S, M>(dir).expect_err("the migration fails"))
}

/// A new field with a default: `via = From`, and `via = TryFrom` for a conversion that can fail
mod via {
    use super::*;
    use crate::{Change, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Narrow {
        counts: RkyvSpace<u32, u32>,
    }

    #[derive(SpaceGroup)]
    pub struct Wide {
        counts: RkyvSpace<u32, u64>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Narrow,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Widen {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct NarrowAgain {
        #[migration(via = TryFrom)]
        counts: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, u32>>,
    }

    #[derive(Schema)]
    #[schema(migrations = [Widen])]
    struct Widened {
        contacts: Wide,
    }

    #[derive(Schema)]
    #[schema(migrations = [Widen, NarrowAgain])]
    struct NarrowedAgain {
        contacts: Narrow,
    }

    #[test]
    fn via_from_converts_every_value_under_its_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| (1..=3).try_for_each(|id| spaces.contacts.counts.insert(tx, id, id * 10)))?;
        let before = entry(dir.path(), "contacts/counts")?.expect("stored");
        migrate::<Widened, Widen>(dir.path())?;

        assert_eq!(read::<Widened, _>(dir.path(), |spaces| rows(&spaces.contacts.counts))?, [(1, 10), (2, 20), (3, 30)]);
        let after = entry(dir.path(), "contacts/counts")?.expect("stored");
        assert_ne!(after.id, before.id, "a changed space is built under a fresh id");
        assert_eq!(after.type_name, "RkyvSpace<u32, u64>");
        Ok(())
    }

    #[test]
    fn a_failed_try_from_names_the_migration_the_space_and_the_key_and_commits_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| spaces.contacts.counts.insert(tx, 1, 1))?;
        migrate::<NarrowedAgain, Widen>(dir.path())?;
        write::<Widened>(dir.path(), |spaces, tx| spaces.contacts.counts.insert(tx, 2, u64::MAX))?;

        let error = failure::<NarrowedAgain, NarrowAgain>(dir.path());
        assert!(
            error
                .starts_with("migration `NarrowAgain`, building `contacts/counts` from `contacts/counts`, at the key 00000002: "),
            "{error}"
        );
        assert_eq!(read::<Widened, _>(dir.path(), |spaces| rows(&spaces.contacts.counts))?, [(1, 1), (2, u64::MAX)]);
        Ok(())
    }
}

/// A new field from another space (enrich), and one from many rows (aggregate)
mod enrich_and_aggregate {
    use super::*;
    use crate::{Change, Read, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Contacts {
        /// A contact's name and organization
        contacts: RkyvSpace<u32, (String, u32)>,
        organizations: RkyvSpace<u32, String>,
        /// Each contact's messages, by contact and message
        messages: RkyvSpace<(u32, u32), String>,
    }

    #[derive(SpaceGroup)]
    pub struct Enriched {
        /// A contact's name, organization name and message count
        contacts: RkyvSpace<u32, (String, String, u32)>,
        organizations: RkyvSpace<u32, String>,
        messages: RkyvSpace<(u32, u32), String>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Contacts,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct ContactDetails {
        organizations: Read<RkyvSpace<u32, String>>,
        messages: Read<RkyvSpace<(u32, u32), String>>,
        contacts: Change<RkyvSpace<u32, (String, u32)>, RkyvSpace<u32, (String, String, u32)>>,
    }

    impl Migration for ContactDetails {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                contacts: old.contacts.map(|id, (name, organization)| {
                    let organization = old.organizations.get(&NoTx, organization)?.map(|name| name.to_string());
                    let messages = old.messages.iter_keys_prefixed(&NoTx, (id,)).count();
                    Ok((name, organization.unwrap_or_default(), u32::try_from(messages)?))
                }),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [ContactDetails])]
    struct After {
        contacts: Enriched,
    }

    #[test]
    fn a_change_reads_other_spaces_by_key_and_by_prefix() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| {
            let contacts = &spaces.contacts;
            contacts.organizations.insert(tx, 7, "Acme".to_owned())?;
            contacts.contacts.insert(tx, 1, ("Ada".to_owned(), 7))?;
            contacts.contacts.insert(tx, 2, ("Bo".to_owned(), 8))?;
            for message in 0..3 {
                contacts.messages.insert(tx, (1, message), "hi".to_owned())?;
            }
            contacts.messages.insert(tx, (3, 0), "elsewhere".to_owned())
        })?;
        migrate::<After, ContactDetails>(dir.path())?;

        let contacts = read::<After, _>(dir.path(), |spaces| rows(&spaces.contacts.contacts))?;
        assert_eq!(contacts, [(1, ("Ada".into(), "Acme".into(), 3)), (2, ("Bo".into(), String::new(), 0))]);
        let messages = read::<After, _>(dir.path(), |spaces| rows(&spaces.contacts.messages))?;
        assert_eq!(messages.len(), 4, "a space it only reads is left as it was");
        Ok(())
    }
}

/// A fix-up of bad data, and dropping some rows: `Change<S, S>`
mod fix_up_and_drop_rows {
    use super::*;
    use crate::{Change, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Contacts {
        emails: RkyvSpace<u32, String>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Contacts,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct LowercaseEmails {
        emails: Change<RkyvSpace<u32, String>, RkyvSpace<u32, String>>,
    }

    impl Migration for LowercaseEmails {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                emails: old.emails.map(|_, email| Ok(email.to_lowercase())),
            }
        }
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct DropBlankEmails {
        emails: Change<RkyvSpace<u32, String>, RkyvSpace<u32, String>>,
    }

    impl Migration for DropBlankEmails {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                emails: old.emails.filter_map(|_, email| Ok((!email.trim().is_empty()).then_some(email))),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [LowercaseEmails, DropBlankEmails])]
    struct After {
        contacts: Contacts,
    }

    #[test]
    fn a_change_to_the_same_type_rewrites_or_drops_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| {
            for (id, email) in [(1, "Ada@Example.org"), (2, " "), (3, "bo@example.org")] {
                spaces.contacts.emails.insert(tx, id, email.to_owned())?;
            }
            Ok(())
        })?;
        migrate::<After, LowercaseEmails>(dir.path())?;
        migrate::<After, DropBlankEmails>(dir.path())?;

        let emails = read::<After, _>(dir.path(), |spaces| rows(&spaces.contacts.emails))?;
        assert_eq!(emails, [(1, "ada@example.org".to_owned()), (3, "bo@example.org".to_owned())]);
        let last = layout(dir.path())?.1.meta.last_migration().cloned().expect("recorded");
        assert_eq!((last.name.as_str(), last.count), ("DropBlankEmails", 2));
        Ok(())
    }
}

/// One space split into several, each target in one pass over the source, and several merged into one
mod split_and_merge {
    use super::*;
    use crate::{Add, Collision, Remove, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Labelled {
        /// `tag:{name}`, or `flag`
        labels: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct Split {
        tags: RkyvSpace<u32, String>,
        flags: RkyvSpace<u32, bool>,
    }

    #[derive(SpaceGroup)]
    pub struct Merged {
        labels: RkyvSpace<u32, String>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Labelled,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct SplitLabels {
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        flags: Add<RkyvSpace<u32, bool>>,
    }

    impl Migration for SplitLabels {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: old
                    .labels
                    .filter_rekey(|id, label| Ok(label.strip_prefix("tag:").map(|tag| (id, tag.to_owned()))))
                    .on_collision(Collision::Fail),
                flags: old
                    .labels
                    .filter_rekey(|id, label| Ok((label == "flag").then_some((id, true))))
                    .on_collision(Collision::Fail),
            }
        }
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct MergeLabels {
        tags: Remove<RkyvSpace<u32, String>>,
        flags: Remove<RkyvSpace<u32, bool>>,
        labels: Add<RkyvSpace<u32, String>>,
    }

    impl Migration for MergeLabels {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            let flags = old.flags.map(|_, _| Ok("flag".to_owned()));
            Self::New {
                labels: old
                    .tags
                    .map(|_, tag| Ok(format!("tag:{tag}")))
                    .chain(flags)
                    .on_collision(Collision::Merge(Box::new(|_, first, second| Ok(format!("{first}+{second}"))))),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [SplitLabels])]
    struct Splitted {
        contacts: Split,
    }

    #[derive(Schema)]
    #[schema(migrations = [SplitLabels, MergeLabels])]
    struct MergedBack {
        contacts: Merged,
    }

    fn labelled(dir: &Path) -> Result<()> {
        write::<Before>(dir, |spaces, tx| {
            for (id, label) in [(1, "tag:red"), (2, "flag"), (3, "tag:blue"), (4, "other")] {
                spaces.contacts.labels.insert(tx, id, label.to_owned())?;
            }
            Ok(())
        })
    }

    #[test]
    fn a_split_builds_every_target_and_removes_its_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        labelled(dir.path())?;
        migrate::<Splitted, SplitLabels>(dir.path())?;

        read::<Splitted, _>(dir.path(), |spaces| {
            assert_eq!(rows(&spaces.contacts.tags)?, [(1, "red".to_owned()), (3, "blue".to_owned())]);
            assert_eq!(rows(&spaces.contacts.flags)?, [(2, true)]);
            Ok(())
        })?;
        assert_eq!(entry(dir.path(), "contacts/labels")?, None);
        Ok(())
    }

    #[test]
    fn a_merge_takes_its_sources_in_chain_order_and_settles_shared_keys_by_its_rule() -> Result<()> {
        let dir = tempfile::tempdir()?;
        labelled(dir.path())?;
        migrate::<MergedBack, SplitLabels>(dir.path())?;
        write::<Splitted>(dir.path(), |spaces, tx| spaces.contacts.flags.insert(tx, 1, true))?;
        migrate::<MergedBack, MergeLabels>(dir.path())?;

        let labels = read::<MergedBack, _>(dir.path(), |spaces| rows(&spaces.contacts.labels))?;
        let expected = [(1, "tag:red+flag"), (2, "flag"), (3, "tag:blue")].map(|(id, label)| (id, label.to_owned()));
        assert_eq!(labels, expected, "the tags come first, so each is the row already there when a flag collides");
        assert_eq!((entry(dir.path(), "contacts/tags")?, entry(dir.path(), "contacts/flags")?), (None, None));
        Ok(())
    }
}

/// Embedded data moved out into a space of its own (normalize), and copied into a lookup space (denormalize)
mod normalize_and_denormalize {
    use super::*;
    use crate::{Add, Change, Collision, Read, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Embedded {
        /// A contact's name and phone numbers
        contacts: RkyvSpace<u32, (String, Vec<String>)>,
    }

    #[derive(SpaceGroup)]
    pub struct Normalized {
        contacts: RkyvSpace<u32, String>,
        /// Each phone number by contact and position
        phones: RkyvSpace<(u32, u32), String>,
        /// Each contact by name
        by_name: RkyvSpace<String, u32>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Embedded,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct PhonesOutOfContacts {
        contacts: Change<RkyvSpace<u32, (String, Vec<String>)>, RkyvSpace<u32, String>>,
        phones: Add<RkyvSpace<(u32, u32), String>>,
    }

    impl Migration for PhonesOutOfContacts {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                contacts: old.contacts.map(|_, (name, _)| Ok(name)),
                phones: old
                    .contacts
                    .flat_map(|id, (_, phones)| Ok((0..).zip(phones).map(move |(position, phone)| ((id, position), phone))))
                    .on_collision(Collision::Fail),
            }
        }
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct ContactsByName {
        contacts: Read<RkyvSpace<u32, String>>,
        by_name: Add<RkyvSpace<String, u32>>,
    }

    impl Migration for ContactsByName {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                by_name: old
                    .contacts
                    .rekey(|id, name| Ok((name, id)))
                    .on_collision(Collision::Merge(Box::new(|_, first, _| Ok(first)))),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [PhonesOutOfContacts, ContactsByName])]
    struct After {
        contacts: Normalized,
    }

    #[test]
    fn embedded_rows_move_out_and_a_lookup_space_is_backfilled() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| {
            let contacts = &spaces.contacts.contacts;
            contacts.insert(tx, 1, ("Ada".to_owned(), vec!["555-1".to_owned(), "555-2".to_owned()]))?;
            contacts.insert(tx, 2, ("Bo".to_owned(), Vec::new()))?;
            contacts.insert(tx, 3, ("Ada".to_owned(), vec!["555-3".to_owned()]))
        })?;
        migrate::<After, PhonesOutOfContacts>(dir.path())?;
        migrate::<After, ContactsByName>(dir.path())?;

        read::<After, _>(dir.path(), |spaces| {
            let contacts = &spaces.contacts;
            assert_eq!(rows(&contacts.contacts)?, [(1, "Ada".to_owned()), (2, "Bo".to_owned()), (3, "Ada".to_owned())]);
            let phones = [((1, 0), "555-1"), ((1, 1), "555-2"), ((3, 0), "555-3")].map(|(key, phone)| (key, phone.to_owned()));
            assert_eq!(rows(&contacts.phones)?, phones);
            assert_eq!(rows(&contacts.by_name)?, [("Ada".to_owned(), 1), ("Bo".to_owned(), 2)], "the first Ada is kept");
            Ok(())
        })
    }
}

/// A new key from the value (rekey), and duplicates merged into one row (dedupe), across the batches a target commits
mod rekey_and_dedupe {
    use super::*;
    use crate::{Change, Collision, RkyvSpace, SpaceGroup};

    /// More rows than one batch holds, so later rows collide with rows an earlier batch committed
    const ROWS: u32 = 10_000;

    #[derive(SpaceGroup)]
    pub struct Visits {
        /// A visit's contact and count, by visit
        visits: RkyvSpace<u32, (u32, u32)>,
    }

    #[derive(SpaceGroup)]
    pub struct ByContact {
        /// Each contact's visits
        visits: RkyvSpace<u32, u32>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Visits,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct VisitsByContact {
        visits: Change<RkyvSpace<u32, (u32, u32)>, RkyvSpace<u32, u32>>,
    }

    impl Migration for VisitsByContact {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                visits: old
                    .visits
                    .rekey(|_, (contact, count)| Ok((contact, count)))
                    .on_collision(Collision::Merge(Box::new(|_, there, arriving| Ok(there + arriving)))),
            }
        }
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct VisitsByContactOnce {
        visits: Change<RkyvSpace<u32, (u32, u32)>, RkyvSpace<u32, u32>>,
    }

    impl Migration for VisitsByContactOnce {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                visits: old.visits.rekey(|_, (contact, count)| Ok((contact, count))).on_collision(Collision::Fail),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [VisitsByContact])]
    struct Merged {
        contacts: ByContact,
    }

    #[derive(Schema)]
    #[schema(migrations = [VisitsByContactOnce])]
    struct Refused {
        contacts: ByContact,
    }

    /// Two visits for each contact, in neighbouring rows
    fn visited(dir: &Path) -> Result<()> {
        write::<Before>(dir, |spaces, tx| {
            (0..ROWS).try_for_each(|visit| spaces.contacts.visits.insert(tx, visit, (visit / 2, 1)))
        })
    }

    #[test]
    fn a_rekey_merges_rows_whose_new_keys_collide_whatever_batch_they_land_in() -> Result<()> {
        let dir = tempfile::tempdir()?;
        visited(dir.path())?;
        migrate::<Merged, VisitsByContact>(dir.path())?;

        let visits = read::<Merged, _>(dir.path(), |spaces| rows(&spaces.contacts.visits))?;
        assert_eq!(visits, (0..ROWS / 2).map(|contact| (contact, 2)).collect::<Vec<_>>());
        Ok(())
    }

    #[test]
    fn a_collision_fails_a_rekey_whose_rule_says_so_naming_the_key_and_the_source() -> Result<()> {
        let dir = tempfile::tempdir()?;
        visited(dir.path())?;
        let error = failure::<Refused, VisitsByContactOnce>(dir.path());
        assert_eq!(
            error,
            "migration `VisitsByContactOnce`, building `contacts/visits` from `contacts/visits`, at the key 00000001: \
             `contacts/visits` already has the key 00000000, and its rule is `Collision::Fail`"
        );
        Ok(())
    }
}

/// A space renamed, into another group too, keeps its id and its rows
mod rename {
    use super::*;
    use crate::{Rename, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Contacts {
        orgs: RkyvSpace<u32, String>,
        notes: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct RenamedContacts {
        organizations: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct People {
        notes: RkyvSpace<u32, String>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Contacts,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct MoveThings {
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        #[migration(to = "people/notes")]
        notes: Rename<RkyvSpace<u32, String>>,
    }

    #[derive(Schema)]
    #[schema(migrations = [MoveThings])]
    struct After {
        contacts: RenamedContacts,
        people: People,
    }

    #[test]
    fn a_rename_moves_the_entry_and_copies_nothing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| {
            spaces.contacts.orgs.insert(tx, 1, "Acme".to_owned())?;
            spaces.contacts.notes.insert(tx, 2, "Called".to_owned())
        })?;
        let notes = entry(dir.path(), "contacts/notes")?.expect("stored");
        migrate::<After, MoveThings>(dir.path())?;

        read::<After, _>(dir.path(), |spaces| {
            assert_eq!(rows(&spaces.contacts.organizations)?, [(1, "Acme".to_owned())]);
            assert_eq!(rows(&spaces.people.notes)?, [(2, "Called".to_owned())]);
            Ok(())
        })?;
        assert_eq!(entry(dir.path(), "people/notes")?, Some(notes));
        assert_eq!((entry(dir.path(), "contacts/orgs")?, entry(dir.path(), "contacts/notes")?), (None, None));
        Ok(())
    }
}

/// Another space folded into a field and removed, with `.consuming`, and the consumed-source check
mod fold_into_a_field {
    use super::*;
    use crate::{Build, Change, Collision, Discard, Read, Remove, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Users {
        users: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct PinnedUsers {
        /// A user's name and the contacts they pinned
        users: RkyvSpace<u32, (String, Vec<u32>)>,
    }

    #[derive(SpaceGroup)]
    pub struct Contacts {
        /// Each contact a user pinned, by user and contact
        pins: RkyvSpace<(u32, u32), bool>,
    }

    #[derive(Schema)]
    struct Before {
        users: Users,
        contacts: Contacts,
    }

    #[derive(Migration)]
    #[migration(group = users)]
    pub struct PinsIntoUsers {
        users: Change<RkyvSpace<u32, String>, RkyvSpace<u32, (String, Vec<u32>)>>,
        #[migration(space = "contacts/pins")]
        pins: Remove<RkyvSpace<(u32, u32), bool>>,
    }

    impl Migration for PinsIntoUsers {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                users: old
                    .users
                    .map(|id, name| {
                        let pinned = old.pins.iter_keys_prefixed(&NoTx, (id,)).map(|key| Ok(key?.get().1));
                        Ok((name, pinned.collect::<Result<_>>()?))
                    })
                    .consuming(&old.pins),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [PinsIntoUsers])]
    struct After {
        users: PinnedUsers,
    }

    #[test]
    fn a_space_read_by_prefix_is_folded_into_its_parent_and_removed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| {
            spaces.users.users.insert(tx, 1, "ada".to_owned())?;
            spaces.users.users.insert(tx, 2, "bo".to_owned())?;
            for contact in [5, 9] {
                spaces.contacts.pins.insert(tx, (1, contact), true)?;
            }
            Ok(())
        })?;
        migrate::<After, PinsIntoUsers>(dir.path())?;

        let users = read::<After, _>(dir.path(), |spaces| rows(&spaces.users.users))?;
        assert_eq!(users, [(1, ("ada".to_owned(), vec![5, 9])), (2, ("bo".to_owned(), Vec::new()))]);
        assert_eq!(entry(dir.path(), "contacts/pins")?, None);
        Ok(())
    }

    /// The same declaration as `PinsIntoUsers`, with a builder that never says it takes the pins over
    #[derive(Migration)]
    #[migration(group = users)]
    pub struct PinsDropped {
        users: Change<RkyvSpace<u32, String>, RkyvSpace<u32, (String, Vec<u32>)>>,
        #[migration(space = "contacts/pins")]
        pins: Remove<RkyvSpace<(u32, u32), bool>>,
    }

    impl Migration for PinsDropped {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                users: old.users.map(|_, name| Ok((name, Vec::new()))),
            }
        }
    }

    /// A change whose builder starts over, and `.consuming` on spaces it reads and discards
    #[derive(Migration)]
    #[migration(group = users)]
    pub struct Misdeclared {
        users: Change<RkyvSpace<u32, String>, RkyvSpace<u32, (String, Vec<u32>)>>,
        #[migration(space = "contacts/pins")]
        pins: Read<RkyvSpace<(u32, u32), bool>>,
        #[migration(space = "contacts/stale")]
        stale: Discard<RkyvSpace<u32, u32>>,
    }

    impl Migration for Misdeclared {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                users: Build::empty().consuming(&old.pins).consuming(&old.stale),
            }
        }
    }

    /// A builder with a collision rule of its own chained into another
    #[derive(Migration)]
    #[migration(group = users)]
    pub struct TwoRules {
        users: Change<RkyvSpace<u32, String>, RkyvSpace<u32, (String, Vec<u32>)>>,
    }

    impl Migration for TwoRules {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            let first = old.users.rekey(|id, name| Ok((id, (name, Vec::new())))).on_collision(Collision::Fail);
            Self::New {
                users: first.chain(Build::empty()).on_collision(Collision::Fail),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [PinsDropped])]
    struct Dropped {
        users: PinnedUsers,
    }

    #[derive(Schema)]
    #[schema(migrations = [Misdeclared])]
    struct Misdeclaring {
        users: PinnedUsers,
        contacts: Contacts,
    }

    #[derive(Schema)]
    #[schema(migrations = [TwoRules])]
    struct Ruled {
        users: PinnedUsers,
    }

    #[test]
    fn rows_a_builder_never_takes_over_are_refused_whether_or_not_there_are_any() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |_, _| Ok(()))?;
        let stored = entry(dir.path(), "users/users")?;

        assert_eq!(
            failure::<Dropped, PinsDropped>(dir.path()),
            "migration `PinsDropped` removes `contacts/pins`, but no builder reads its rows. If a builder reads them by \
             key, add `.consuming(&old.pins)` to it. Use `Discard` if they're meant to be dropped."
        );
        assert_eq!(
            failure::<Misdeclaring, Misdeclared>(dir.path()),
            [
                "migration `Misdeclared` changes `users/users`, but its builder doesn't read its old rows (it's \
                 `Build::empty()`, fixed rows or built from other spaces). Use `Discard` and declare it again if it's \
                 meant to start over.",
                "`Misdeclared` marks `contacts/pins` as consumed, but only reads it. Remove the `.consuming`, or `Remove` \
                 the space.",
                "`Misdeclared` marks `contacts/stale` as consumed, but discards it, which drops its rows on purpose. \
                 Remove the `.consuming`, or `Remove` the space.",
            ]
            .join("\n")
        );
        assert_eq!(
            failure::<Ruled, TwoRules>(dir.path()),
            "migration `TwoRules` builds `users/users` with a builder that has an `on_collision` of its own chained into \
             another, but one rule decides every collision. Give `on_collision` once, after the last `chain`."
        );
        let (_database, layout) = layout(dir.path())?;
        assert_eq!(layout.meta.entry("users/users").cloned(), stored, "nothing was written");
        assert!(layout.meta.in_progress().is_none() && layout.meta.last_migration().is_none());
        Ok(())
    }
}

/// What a migration finds in the store before it starts
mod before_state {
    use super::*;
    use crate::meta::pending_rebuilds;
    use crate::{Add, Change, Dedicated, Placement, Read, RkyvSpace, SpaceGroup};

    #[derive(SpaceGroup)]
    pub struct Contacts {
        contacts: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct WithTags {
        contacts: RkyvSpace<u32, String>,
        #[space(options = Dedicated::new(1024 * 1024))]
        tags: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct WithNotes {
        contacts: RkyvSpace<u32, String>,
        notes: RkyvSpace<u32, u64>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Contacts,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct TagContacts {
        contacts: Read<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
    }

    impl Migration for TagContacts {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: old.contacts.map(|_, name| Ok(format!("tag of {name}"))),
            }
        }
    }

    /// A change to a space a release the store skipped introduced, so the store has no entry for it yet
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct WidenNotes {
        #[migration(via = From)]
        notes: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    #[derive(Schema)]
    #[schema(migrations = [TagContacts])]
    struct Tagged {
        contacts: WithTags,
    }

    #[derive(Schema)]
    #[schema(migrations = [WidenNotes])]
    struct Widened {
        contacts: WithNotes,
    }

    /// A dev build that declared `tags` before `TagContacts` was written
    #[derive(Schema)]
    struct TaggedByHand {
        contacts: WithTags,
    }

    /// A dev build that declared `notes` as its new type before `WidenNotes` was written
    #[derive(Schema)]
    struct WidenedByHand {
        contacts: WithNotes,
    }

    #[derive(SpaceGroup)]
    pub struct WithNoted {
        contacts: RkyvSpace<u32, String>,
        notes: RkyvSpace<u32, u64>,
        noted: RkyvSpace<u32, bool>,
    }

    /// A builder reading a space the store has no entry for, every way a closure can
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct NoteContacts {
        contacts: Read<RkyvSpace<u32, String>>,
        notes: Read<RkyvSpace<u32, u64>>,
        noted: Add<RkyvSpace<u32, bool>>,
    }

    impl Migration for NoteContacts {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            let notes = &old.notes;
            Self::New {
                noted: old.contacts.map(|id, _| {
                    let read = [
                        notes.get(&NoTx, id)?.is_some(),
                        notes.contains_key(&NoTx, id)?,
                        notes.size_of(&NoTx, id)?.is_some(),
                        notes.iter(&NoTx).next().is_some(),
                        notes.iter_keys_prefixed(&NoTx, id).next().is_some(),
                        !notes.is_empty(&NoTx)?,
                        notes.estimate().is_none_or(|estimate| estimate.items > 0),
                    ];
                    Ok(read.contains(&true))
                }),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [NoteContacts])]
    struct Noted {
        contacts: WithNoted,
    }

    #[test]
    fn a_target_is_placed_as_the_schema_places_its_name() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| spaces.contacts.contacts.insert(tx, 1, "Ada".to_owned()))?;
        migrate::<Tagged, TagContacts>(dir.path())?;

        let tags = entry(dir.path(), "contacts/tags")?.expect("built");
        assert_eq!(tags.tree, format!("space#{}", tags.id));
        assert_eq!(read::<Tagged, _>(dir.path(), |spaces| rows(&spaces.contacts.tags))?, [(1, "tag of Ada".to_owned())]);
        Ok(())
    }

    #[test]
    fn an_empty_space_in_a_targets_way_is_replaced_and_one_with_rows_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<TaggedByHand>(dir.path(), |spaces, tx| spaces.contacts.contacts.insert(tx, 1, "Ada".to_owned()))?;
        let squatter = entry(dir.path(), "contacts/tags")?.expect("staged");
        migrate::<Tagged, TagContacts>(dir.path())?;
        let tags = entry(dir.path(), "contacts/tags")?.expect("built");
        assert_ne!(tags.id, squatter.id);
        assert!(!layout(dir.path())?.0.keyspace_exists(&squatter.tree), "the empty space's tree is dropped");

        let dir = tempfile::tempdir()?;
        write::<TaggedByHand>(dir.path(), |spaces, tx| spaces.contacts.tags.insert(tx, 9, "mine".to_owned()))?;
        assert_eq!(
            failure::<Tagged, TagContacts>(dir.path()),
            "migration `TagContacts` adds `contacts/tags`, but the store already has a `contacts/tags` with rows, stored \
             as `RkyvSpace<u32, String>`. Merging the two isn't something to guess at, so empty that space or discard it \
             in a migration before this one."
        );
        Ok(())
    }

    #[test]
    fn a_space_the_store_has_no_entry_for_reads_as_empty() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |_, _| Ok(()))?;
        migrate::<Widened, WidenNotes>(dir.path())?;

        let notes = entry(dir.path(), "contacts/notes")?.expect("built");
        assert_eq!(notes.type_name, "RkyvSpace<u32, u64>");
        assert!(read::<Widened, _>(dir.path(), |spaces| rows(&spaces.contacts.notes))?.is_empty());

        let dir = tempfile::tempdir()?;
        write::<Before>(dir.path(), |spaces, tx| spaces.contacts.contacts.insert(tx, 1, "Ada".to_owned()))?;
        migrate::<Noted, NoteContacts>(dir.path())?;
        assert_eq!(read::<Noted, _>(dir.path(), |spaces| rows(&spaces.contacts.noted))?, [(1, false)]);
        Ok(())
    }

    #[test]
    fn an_empty_derived_space_in_a_targets_way_takes_the_rebuild_it_was_owed_with_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stage = |initializer: &mut crate::database::DatabaseInitializer| {
            let mut group = initializer.group("contacts");
            let contacts = group.stage::<RkyvSpace<u32, String>, _>("contacts", Placement::Shared, None)?;
            let tags = group.stage::<RkyvSpace<u32, String>, _>("tags", Placement::Shared, Some("Tagger"))?;
            Ok((contacts, tags))
        };
        drop(Database::open_staged(DatabaseConfig::new(dir.path()), stage, || Ok(()))?);
        migrate::<Tagged, TagContacts>(dir.path())?;

        let (database, layout) = layout(dir.path())?;
        assert_eq!(pending_rebuilds(&NoTx, &database, layout.meta.keyspace())?, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn a_space_stored_as_another_type_than_declared_is_refused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        write::<WidenedByHand>(dir.path(), |_, _| Ok(()))?;
        assert_eq!(
            failure::<Widened, WidenNotes>(dir.path()),
            "migration `WidenNotes`, field `notes`: its old type is `RkyvSpace<u32, u32>`, but the store has \
             `contacts/notes` as `RkyvSpace<u32, u64>`"
        );
        Ok(())
    }
}

/// Each point a crash or a failure stops a migration at, and what the next attempt finds
mod recovery {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};

    use fjall::{Guard, KeyspaceCreateOptions, Slice};

    use super::*;
    use crate::{Add, Collision, Dedicated, Readable, Remove, RkyvSpace, SpaceGroup};

    /// Enough rows that building them commits batches before the last
    const ROWS: u32 = 5000;

    #[derive(SpaceGroup)]
    pub struct Labelled {
        #[space(options = Dedicated::new(1024 * 1024))]
        labels: RkyvSpace<u32, String>,
        notes: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct Tagged {
        #[space(options = Dedicated::new(1024 * 1024))]
        tags: RkyvSpace<u32, String>,
        counts: RkyvSpace<u32, u32>,
        notes: RkyvSpace<u32, String>,
    }

    /// The same, with a space a build in between added
    #[derive(SpaceGroup)]
    pub struct LabelledAndMore {
        #[space(options = Dedicated::new(1024 * 1024))]
        labels: RkyvSpace<u32, String>,
        notes: RkyvSpace<u32, String>,
        more: RkyvSpace<u32, String>,
    }

    #[derive(SpaceGroup)]
    pub struct TaggedAndMore {
        #[space(options = Dedicated::new(1024 * 1024))]
        tags: RkyvSpace<u32, String>,
        counts: RkyvSpace<u32, u32>,
        notes: RkyvSpace<u32, String>,
        more: RkyvSpace<u32, String>,
    }

    #[derive(Schema)]
    struct Before {
        contacts: Labelled,
    }

    #[derive(Schema)]
    struct BeforeAndMore {
        contacts: LabelledAndMore,
    }

    /// What goes wrong in the builders of `LabelsToTags`, like code with a bug that's fixed before the next start
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        /// The tags' builder fails on the last label
        Error,
        /// Every tag gets the same key, which its rule fails on
        Collision,
    }

    thread_local! {
        static FAULT: Cell<Fault> = const { Cell::new(Fault::None) };
        /// Each row each builder was handed on this thread, in order
        static HANDED: RefCell<Vec<(&'static str, u32)>> = const { RefCell::new(Vec::new()) };
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct LabelsToTags {
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        counts: Add<RkyvSpace<u32, u32>>,
    }

    impl Migration for LabelsToTags {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            let handed = |target, id| HANDED.with_borrow_mut(|handed| handed.push((target, id)));
            let tags = match FAULT.get() {
                Fault::Collision => old.labels.rekey(|_, label| Ok((0, label))).on_collision(Collision::Fail),
                fault => old.labels.map(move |id, label| {
                    handed("tags", id);
                    match fault == Fault::Error && id == ROWS - 1 {
                        true => anyhow::bail!("this label is broken"),
                        false => Ok(label),
                    }
                }),
            };
            Self::New {
                tags,
                counts: old.labels.map(move |id, label| {
                    handed("counts", id);
                    Ok(u32::try_from(label.len())?)
                }),
            }
        }
    }

    #[derive(Schema)]
    #[schema(migrations = [LabelsToTags])]
    struct After {
        contacts: Tagged,
    }

    #[derive(Schema)]
    #[schema(migrations = [LabelsToTags])]
    struct AfterAndMore {
        contacts: TaggedAndMore,
    }

    fn label(id: u32) -> String {
        format!("label {id}")
    }

    /// A store before `LabelsToTags`, with a shared space it doesn't touch beside the dedicated one it splits
    fn labelled(dir: &Path) -> Result<SpaceEntry> {
        write::<Before>(dir, |spaces, tx| {
            (0..ROWS).try_for_each(|id| spaces.contacts.labels.insert(tx, id, label(id)))?;
            spaces.contacts.notes.insert(tx, 1, "untouched".to_owned())
        })?;
        Ok(entry(dir, "contacts/labels")?.expect("stored"))
    }

    /// Every row of every tree of the store at `dir`, its meta included
    fn dump(dir: &Path) -> Result<BTreeMap<String, Vec<(Slice, Slice)>>> {
        let (database, _layout) = layout(dir)?;
        let mut dump = BTreeMap::new();
        for name in database.list_keyspace_names() {
            let keyspace = database.keyspace(&name, KeyspaceCreateOptions::default)?;
            let rows = Readable::iter(&NoTx, &database, &keyspace).map(Guard::into_inner).collect::<fjall::Result<_>>()?;
            dump.insert(name.to_string(), rows);
        }
        Ok(dump)
    }

    /// Throws away the migration in progress, as the next open does before anything else
    fn clean_up(dir: &Path) -> Result<()> {
        layout(dir)?.1.clean_up_migration()
    }

    /// The ids of the targets the migration in progress reserved, if it got that far
    fn reserved(dir: &Path) -> Result<Option<Vec<u16>>> {
        let (_database, layout) = layout(dir)?;
        Ok(layout.meta.in_progress().map(|in_progress| in_progress.ids.iter().map(|(id, _)| *id).collect()))
    }

    /// The ids `LabelsToTags` built its targets under
    fn built(dir: &Path) -> Result<Vec<u16>> {
        [entry(dir, "contacts/tags")?, entry(dir, "contacts/counts")?]
            .into_iter()
            .map(|entry| Ok(entry.expect("built").id))
            .collect()
    }

    /// Checks the store at `dir` is exactly where `LabelsToTags` left it, whatever stopped the attempts before
    fn assert_migrated(dir: &Path, labels: &SpaceEntry) -> Result<()> {
        read::<After, _>(dir, |spaces| {
            let tags: Vec<_> = (0..ROWS).map(|id| (id, label(id))).collect();
            assert_eq!(rows(&spaces.contacts.tags)?, tags);
            let counts: Vec<_> = (0..ROWS).map(|id| (id, u32::try_from(label(id).len()).expect("short"))).collect();
            assert_eq!(rows(&spaces.contacts.counts)?, counts);
            assert_eq!(rows(&spaces.contacts.notes)?, [(1, "untouched".to_owned())]);
            Ok(())
        })?;
        let (database, layout) = layout(dir)?;
        assert!(layout.meta.in_progress().is_none());
        assert_eq!(layout.meta.last_migration().map(|last| (last.name.as_str(), last.count)), Some(("LabelsToTags", 1)));
        assert!(layout.meta.entry("contacts/labels").is_none());
        assert!(!database.keyspace_exists(&labels.tree), "the removed space's tree is dropped");
        Ok(())
    }

    /// Checks the store at `dir` still has `labels` and none of the targets, as it was before the migration
    fn assert_not_migrated(dir: &Path, labels: &SpaceEntry) -> Result<()> {
        let (database, layout) = layout(dir)?;
        assert_eq!(layout.meta.entry("contacts/labels"), Some(labels));
        assert!(database.keyspace_exists(&labels.tree), "the old space is never freed before the commit");
        assert!(layout.meta.entry("contacts/tags").is_none() && layout.meta.entry("contacts/counts").is_none());
        assert!(layout.meta.last_migration().is_none());
        Ok(())
    }

    /// Each way an attempt stops before its commit: a crash at each point, and a builder or a collision rule failing
    const UNCOMMITTED: [(Option<Step>, Fault); 7] = [
        (Some(Step::Described), Fault::None),
        (Some(Step::Reserving), Fault::None),
        (Some(Step::Reserved), Fault::None),
        (Some(Step::Building), Fault::None),
        (Some(Step::Built), Fault::None),
        (None, Fault::Error),
        (None, Fault::Collision),
    ];

    /// Runs `LabelsToTags` on the store at `dir` until `step`, or until `fault` fails it
    fn stop(dir: &Path, step: Option<Step>, fault: Fault) {
        match step {
            Some(step) => crash::<After, LabelsToTags>(dir, step),
            None => {
                FAULT.set(fault);
                let error = failure::<After, LabelsToTags>(dir);
                FAULT.set(Fault::None);
                let expected = match fault {
                    Fault::Error => format!(
                        "migration `LabelsToTags`, building `contacts/tags` from `contacts/labels`, at the key {:08x}: \
                         this label is broken",
                        ROWS - 1
                    ),
                    _ => "migration `LabelsToTags`, building `contacts/tags` from `contacts/labels`, at the key 00000001: \
                          `contacts/tags` already has the key 00000000, and its rule is `Collision::Fail`"
                        .to_owned(),
                };
                assert_eq!(error, expected);
            }
        }
    }

    #[test]
    fn an_attempt_that_stops_before_its_commit_leaves_the_store_exactly_at_the_migration_before() -> Result<()> {
        for (step, fault) in UNCOMMITTED {
            let dir = tempfile::tempdir()?;
            let labels = labelled(dir.path())?;
            let before = dump(dir.path())?;
            stop(dir.path(), step, fault);
            assert_not_migrated(dir.path(), &labels)?;

            let ids = reserved(dir.path())?;
            assert_eq!(ids.is_some(), !matches!(step, Some(Step::Described)), "{step:?}: reserved");
            clean_up(dir.path())?;
            assert!(dump(dir.path())? == before, "{step:?} {:?}: the store is as it was, its ids handed back", fault as u8);

            migrate::<After, LabelsToTags>(dir.path())?;
            assert_migrated(dir.path(), &labels)?;
            if let Some(ids) = ids {
                assert_eq!(built(dir.path())?, ids, "{step:?}: the rerun takes the ids handed back");
            }
        }
        Ok(())
    }

    #[test]
    fn an_attempt_stopped_after_its_commit_is_done_and_frees_the_old_space_only_once_synced() -> Result<()> {
        for step in [Step::MigrationCommitted, Step::MigrationSynced] {
            let dir = tempfile::tempdir()?;
            let labels = labelled(dir.path())?;
            crash::<After, LabelsToTags>(dir.path(), step);
            let (database, layout) = layout(dir.path())?;
            assert!(database.keyspace_exists(&labels.tree), "{step:?}: the old space is still there");
            assert!(layout.meta.in_progress().is_none() && layout.meta.last_migration().is_some());
            drop((database, layout));

            let committed = dump(dir.path())?;
            migrate::<After, LabelsToTags>(dir.path())?;
            assert!(dump(dir.path())? == committed, "{step:?}: a committed migration never runs again");
            // The open's `finish` drops the tree the commit left unnamed
            assert_migrated(dir.path(), &labels)?;
        }
        Ok(())
    }

    /// Every space has an id of its own
    fn assert_ids_distinct(dir: &Path) -> Result<()> {
        let (_database, layout) = layout(dir)?;
        let ids: Vec<u16> = layout.meta.spaces().map(|(_, entry)| entry.id).collect();
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len(), "{ids:?}");
        Ok(())
    }

    #[test]
    fn ids_reserved_before_something_took_more_are_never_handed_out_again() -> Result<()> {
        let dir = tempfile::tempdir()?;
        labelled(dir.path())?;
        crash::<After, LabelsToTags>(dir.path(), Step::Built);
        let reserved = reserved(dir.path())?.expect("reserved");

        // Something unforeseen took an id past the reserved ones, so handing them back could hand that one out again
        let taken = {
            let (_database, mut layout) = layout(dir.path())?;
            let taken = layout.meta.new_id()?;
            let mut writer = layout.meta_writer();
            layout.meta.record_next_id(&mut writer);
            layout.commit_meta(writer)?;
            taken
        };
        assert!(reserved.iter().all(|id| *id < taken));
        migrate::<After, LabelsToTags>(dir.path())?;

        let built = built(dir.path())?;
        assert!(built.iter().all(|id| *id > taken), "{built:?} come after {taken}, so the reserved ones go unused");
        assert_ids_distinct(dir.path())
    }

    #[test]
    fn a_build_without_the_migration_throws_it_away_and_takes_the_ids_it_hands_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        labelled(dir.path())?;
        crash::<After, LabelsToTags>(dir.path(), Step::Built);
        let reserved = reserved(dir.path())?.expect("reserved");

        // The previous build opens the store again, and adds a space
        drop(Database::<BeforeAndMore>::open(DatabaseConfig::new(dir.path()))?);
        assert_eq!(self::reserved(dir.path())?, None, "the open threw the migration away");
        let more = entry(dir.path(), "contacts/more")?.expect("added").id;
        assert_eq!(Some(&more), reserved.iter().min(), "the new space takes the lowest id handed back");
        assert_not_migrated(dir.path(), &entry(dir.path(), "contacts/labels")?.expect("stored"))?;

        migrate::<AfterAndMore, LabelsToTags>(dir.path())?;
        assert!(built(dir.path())?.iter().all(|id| *id > more));
        assert_ids_distinct(dir.path())
    }

    #[test]
    fn a_split_reads_its_source_once_handing_each_row_to_every_target_in_key_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        labelled(dir.path())?;
        HANDED.with_borrow_mut(Vec::clear);
        migrate::<After, LabelsToTags>(dir.path())?;

        let handed = HANDED.take();
        let expected: Vec<_> = (0..ROWS).flat_map(|id| [("tags", id), ("counts", id)]).collect();
        assert!(handed == expected, "each row goes to both targets before the next is read");
        Ok(())
    }
}
