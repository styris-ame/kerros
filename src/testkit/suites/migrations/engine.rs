//! How the engine runs a migration (4.4) and catches rows dropped by mistake (4.7): the store before it, the
//! consumed-source check, a source read once for every target that shares it, where targets are built, what's freed,
//! the free space check, and errors that say where they happened

use std::cell::RefCell;
use std::collections::BTreeMap;

use anyhow::{Result, bail};
use bytesize::ByteSize;
use kerros::prelude::*;
use kerros::testkit::probe::{force_free_space, take_room_checks, take_scans};
use kerros::testkit::world::*;
use kerros::testkit::{Failed, MigrationRun, run_migration};
use kerros::{Add, Build, Change, Collision, Dedicated, Discard, Migration, NoTx, Placement, Read, Remove, Rename, RkyvSpace};

use super::names::{ArchiveNotes, MoveOrgsAndNotes};
use super::*;

const NOTES: u32 = 30_000;

fn tags(count: u32) -> Vec<(TagKeyV1, TagV1)> {
    (0..count)
        .map(|n| {
            (
                TagKeyV1 {
                    name: format!("tag {n:06}"),
                },
                TagV1 {
                    label: format!("Tag {n}"),
                },
            )
        })
        .collect()
}

#[test]
fn an_old_space_the_store_has_no_entry_for_reads_as_empty() -> Result<()> {
    let migrated = run_migration::<super::fields::JoinOrgs>()?
        .seed::<ContactsV2>("contacts/contacts", (0..10_000).map(|id| contact_v2(id, 10_000)))?
        .run()?;
    let expected = (0..10_000).map(|id| {
        let (key, contact) = contact_v2(id, 10_000);
        (
            key,
            ContactV3 {
                name: contact.name,
                email: contact.email,
                org: None,
                notes: 0,
            },
        )
    });
    migrated.assert_rows::<ContactsV3>("contacts/contacts", expected)?;
    assert_eq!(migrated.spaces(), ["contacts/contacts"], "a space it only reads isn't created");
    audited(&migrated)?;

    let migrated = run_migration::<ArchiveNotes>()?.run()?;
    migrated.assert_rows::<NotesV2>("contacts/archived", [])?;
    assert_eq!(migrated.spaces(), ["contacts/archived"], "a removed space that was never there is nothing to forget");
    audited(&migrated)?;

    let migrated = run_migration::<MoveOrgsAndNotes>()?.seed::<OrgsV2>("contacts/orgs", (0..100).map(org_v2))?.run()?;
    assert_eq!(migrated.spaces(), ["contacts/organizations"], "a rename of a space that was never there moves nothing");
    audited(&migrated)
}

/// Seeds the notes for [`SplitPinnedNotes`], with `squatter` already where a target goes
fn split_with(squatter: &str, placement: Placement, rows: Vec<(TagKeyV1, TagV1)>) -> Result<MigrationRun<SplitPinnedNotes>> {
    run_migration::<SplitPinnedNotes>()?
        .seed::<NotesV2>("contacts/notes", notes_v2(NOTES))?
        .seed_placed::<Tags>(squatter, placement, rows)
}

#[test]
fn an_empty_space_where_an_add_goes_is_replaced_and_freed() -> Result<()> {
    for placement in [Placement::Shared, Placement::Dedicated(dedicated())] {
        let migrated = split_with("contacts/pinned", placement.clone(), Vec::new())?.run()?;
        let (pinned, loose): (Vec<_>, Vec<_>) = notes_v2(NOTES).into_iter().partition(|(_, note)| note.pinned);
        migrated.assert_rows::<NotesV2>("contacts/pinned", pinned)?;
        migrated.assert_rows::<NotesV2>("contacts/loose", loose)?;
        let entry = &migrated.raw().meta()?.spaces["contacts/pinned"];
        assert_eq!(entry.hash, <NotesV2 as kerros::SpaceType>::HASH, "{placement:?}: replaced by the target");
        assert_freed(&migrated, &["contacts/pinned"])?;
        audited(&migrated)?;
    }
    Ok(())
}

#[test]
fn an_empty_space_where_a_rename_goes_is_replaced_by_the_renamed_one() -> Result<()> {
    for placement in [Placement::Shared, Placement::Dedicated(dedicated())] {
        let migrated = run_migration::<MoveOrgsAndNotes>()?
            .seed::<OrgsV2>("contacts/orgs", (0..20_000).map(org_v2))?
            .seed_placed::<Tags>("contacts/organizations", placement.clone(), Vec::new())?
            .run()?;
        let after = migrated.raw().meta()?.spaces;
        assert_eq!(after["contacts/organizations"], migrated.before().spaces["contacts/orgs"], "{placement:?}");
        migrated.assert_rows::<OrgsV2>("contacts/organizations", (0..20_000).map(org_v2))?;
        assert_freed(&migrated, &["contacts/organizations"])?;
        audited(&migrated)?;
    }
    Ok(())
}

#[test]
fn a_space_with_rows_where_an_add_or_a_rename_goes_fails_naming_both_and_commits_nothing() -> Result<()> {
    let failed = split_with("contacts/pinned", Placement::Shared, tags(10))?.failure()?;
    assert_eq!(
        failed.error,
        "migration `SplitPinnedNotes` adds `contacts/pinned`, but the store already has a `contacts/pinned` with rows, \
         stored as `RkyvSpace<TagKeyV1, TagV1>`. Merging the two isn't something to guess at, so empty that space or \
         discard it in a migration before this one."
    );
    assert_eq!(failed.written()?, ["meta: pre_migration_backup"], "only the backup is recorded");
    assert_thrown_away(&failed)?;

    let failed = run_migration::<MoveOrgsAndNotes>()?
        .seed::<OrgsV2>("contacts/orgs", (0..1_000).map(org_v2))?
        .seed_placed::<Tags>("contacts/organizations", dedicated(), tags(10))?
        .failure()?;
    assert_eq!(
        failed.error,
        "migration `MoveOrgsAndNotes` renames `contacts/orgs` to `contacts/organizations`, but the store already has a \
         `contacts/organizations` with rows, stored as `RkyvSpace<TagKeyV1, TagV1>`. Merging the two isn't something to \
         guess at, so empty that space or discard it in a migration before this one."
    );
    assert_thrown_away(&failed)
}

#[test]
fn an_old_space_stored_as_another_type_fails_naming_the_field_and_both_types() -> Result<()> {
    let failed = run_migration::<AddEmails>()?
        .seed::<ContactsV2>("contacts/contacts", (0..1_000).map(|id| contact_v2(id, 1_000)))?
        .failure()?;
    assert_eq!(
        failed.error,
        "migration `AddEmails`, field `contacts`: its old type is `RkyvSpace<ContactKeyV1, ContactV1>`, but the store has \
         `contacts/contacts` as `RkyvSpace<ContactKeyV1, ContactV2>`"
    );
    assert_thrown_away(&failed)
}

/// Labels removed, and the tags they were for built with none of their rows
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ForgetLabels {
    labels: Remove<Tags>,
    tags: Add<Tags>,
}

impl Migration for ForgetLabels {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: Build::empty(),
        }
    }
}

/// Contacts rebuilt from an archive of them, never reading their own rows
#[derive(Migration)]
#[migration(group = contacts)]
pub struct RestoreContacts {
    archive: Read<Contacts>,
    contacts: Change<Contacts, Contacts>,
}

impl Migration for RestoreContacts {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.archive.copy(),
        }
    }
}

/// Contacts emptied by a change that builds nothing
#[derive(Migration)]
#[migration(group = contacts)]
pub struct EmptyContacts {
    contacts: Change<Contacts, Contacts>,
}

impl Migration for EmptyContacts {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: Build::empty(),
        }
    }
}

/// Fails unless `M` fails the same way on an empty store and on one with rows in every space it names, before writing
/// anything, and returns that error
fn refused_whatever_the_rows<M: Migration>(seed: impl FnOnce(MigrationRun<M>) -> Result<MigrationRun<M>>) -> Result<String> {
    let empty = run_migration::<M>()?.failure()?;
    assert_eq!(empty.written()?, Vec::<String>::new(), "the refusal on an empty store wrote nothing");
    let full = seed(run_migration::<M>()?)?.failure()?;
    assert_eq!(full.written()?, Vec::<String>::new(), "the refusal on a full store wrote nothing");
    assert_eq!(empty.error, full.error, "the rows make no difference");
    Ok(full.error)
}

#[test]
fn a_remove_no_builder_reads_is_refused_on_an_empty_store_as_on_a_full_one() -> Result<()> {
    let error = refused_whatever_the_rows::<ForgetLabels>(|run| run.seed::<Tags>("contacts/labels", tags(20_000)))?;
    assert_eq!(
        error,
        "migration `ForgetLabels` removes `contacts/labels`, but no builder reads its rows. If a builder reads them by \
         key, add `.consuming(&old.labels)` to it. Use `Discard` if they're meant to be dropped."
    );
    Ok(())
}

#[test]
fn a_change_built_from_other_spaces_or_from_nothing_is_refused_on_an_empty_store_as_on_a_full_one() -> Result<()> {
    let refusal = |name: &str| {
        format!(
            "migration `{name}` changes `contacts/contacts`, but its builder doesn't read its old rows (it's \
             `Build::empty()`, fixed rows or built from other spaces). Use `Discard` and declare it again if it's meant to \
             start over."
        )
    };
    let error = refused_whatever_the_rows::<RestoreContacts>(|run| {
        run.seed::<Contacts>("contacts/contacts", (0..20_000).map(contact))?
            .seed::<Contacts>("contacts/archive", (0..20_000).map(contact))
    })?;
    assert_eq!(error, refusal("RestoreContacts"));
    let error =
        refused_whatever_the_rows::<EmptyContacts>(|run| run.seed::<Contacts>("contacts/contacts", (0..20_000).map(contact)))?;
    assert_eq!(error, refusal("EmptyContacts"));
    Ok(())
}

/// Contacts started over empty, saying their old rows are taken over, which counts though nothing reads them
#[derive(Migration)]
#[migration(group = contacts)]
pub struct EmptyContactsOnPurpose {
    contacts: Change<Contacts, Contacts>,
}

impl Migration for EmptyContactsOnPurpose {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: Build::empty().consuming(&old.contacts),
        }
    }
}

/// Labels removed, consumed by the contacts' builder, which never looks one up
#[derive(Migration)]
#[migration(group = contacts)]
pub struct LabelsConsumedByContacts {
    labels: Remove<Tags>,
    contacts: Change<Contacts, Contacts>,
}

impl Migration for LabelsConsumedByContacts {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.copy().consuming(&old.labels),
        }
    }
}

#[test]
fn consuming_counts_as_taking_a_space_s_rows_over() -> Result<()> {
    let migrated = run_migration::<EmptyContactsOnPurpose>()?
        .seed::<Contacts>("contacts/contacts", (0..20_000).map(contact))?
        .run()?;
    migrated.assert_rows::<Contacts>("contacts/contacts", [])?;
    audited(&migrated)?;

    let migrated = run_migration::<LabelsConsumedByContacts>()?
        .seed::<Contacts>("contacts/contacts", (0..20_000).map(contact))?
        .seed::<Tags>("contacts/labels", tags(20_000))?
        .run()?;
    migrated.assert_rows::<Contacts>("contacts/contacts", (0..20_000).map(contact))?;
    assert_eq!(migrated.spaces(), ["contacts/contacts"], "the labels it never looked up are dropped with their space");
    assert_eq!(migrated.raw().rows("shared")?.len(), 20_000, "and none of their rows is left");
    audited(&migrated)
}

/// Contacts claiming to take over the organizations they only read
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ConsumingARead {
    orgs: Read<Orgs>,
    contacts: Change<Contacts, Contacts>,
}

impl Migration for ConsumingARead {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.copy().consuming(&old.orgs),
        }
    }
}

/// Contacts claiming to take over the tags the migration discards
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ConsumingADiscard {
    tags: Discard<Tags>,
    contacts: Change<Contacts, Contacts>,
}

impl Migration for ConsumingADiscard {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.copy().consuming(&old.tags),
        }
    }
}

/// Contacts claiming to take over the organizations the migration renames, which keeps their rows
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ConsumingARename {
    #[migration(to = "organizations")]
    orgs: Rename<Orgs>,
    contacts: Change<Contacts, Contacts>,
}

impl Migration for ConsumingARename {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.copy().consuming(&old.orgs),
        }
    }
}

#[test]
fn consuming_a_space_the_migration_reads_discards_or_renames_is_refused() -> Result<()> {
    let orgs = (0..2_000u16).map(|id| {
        (
            OrgKeyV1 {
                id,
            },
            OrgV1 {
                name: format!("Org {id}"),
            },
        )
    });
    let error = refused_whatever_the_rows::<ConsumingARead>(|run| {
        run.seed::<Contacts>("contacts/contacts", (0..2_000).map(contact))?
            .seed::<Orgs>("contacts/orgs", orgs.clone())
    })?;
    assert_eq!(
        error,
        "`ConsumingARead` marks `contacts/orgs` as consumed, but only reads it. Remove the `.consuming`, or `Remove` the \
         space."
    );
    let error = refused_whatever_the_rows::<ConsumingADiscard>(|run| {
        run.seed::<Contacts>("contacts/contacts", (0..2_000).map(contact))?.seed::<Tags>("contacts/tags", tags(2_000))
    })?;
    assert_eq!(
        error,
        "`ConsumingADiscard` marks `contacts/tags` as consumed, but discards it, which drops its rows on purpose. Remove \
         the `.consuming`, or `Remove` the space."
    );
    let error = refused_whatever_the_rows::<ConsumingARename>(|run| {
        run.seed::<Contacts>("contacts/contacts", (0..2_000).map(contact))?
            .seed::<Orgs>("contacts/orgs", orgs.clone())
    })?;
    assert_eq!(
        error,
        "`ConsumingARename` marks `contacts/orgs` as consumed, but renames it, which keeps its rows. Remove the \
         `.consuming`, or `Remove` the space."
    );
    Ok(())
}

/// Every refusal of a migration's descriptions at once, each on its own line
#[derive(Migration)]
#[migration(group = contacts)]
pub struct EveryMistake {
    labels: Remove<Tags>,
    orgs: Read<Orgs>,
    contacts: Change<Contacts, Contacts>,
    tags: Add<Tags>,
}

impl Migration for EveryMistake {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let first = Collision::Merge(Box::new(|_, first, _| Ok(first)));
        Self::New {
            contacts: Build::empty().consuming(&old.orgs),
            tags: Build::empty().chain(Build::empty().chain(Build::empty()).on_collision(first)).on_collision(Collision::Fail),
        }
    }
}

#[test]
fn every_mistake_in_a_migration_s_descriptions_is_named_at_once() -> Result<()> {
    let error = refused_whatever_the_rows::<EveryMistake>(|run| {
        run.seed::<Contacts>("contacts/contacts", (0..1_000).map(contact))?
            .seed::<Tags>("contacts/labels", tags(1_000))
    })?;
    assert_eq!(
        error.lines().collect::<Vec<_>>(),
        [
            "migration `EveryMistake` builds `contacts/tags` with a builder that has an `on_collision` of its own chained \
             into another, but one rule decides every collision. Give `on_collision` once, after the last `chain`.",
            "migration `EveryMistake` changes `contacts/contacts`, but its builder doesn't read its old rows (it's \
             `Build::empty()`, fixed rows or built from other spaces). Use `Discard` and declare it again if it's meant \
             to start over.",
            "migration `EveryMistake` removes `contacts/labels`, but no builder reads its rows. If a builder reads them by \
             key, add `.consuming(&old.labels)` to it. Use `Discard` if they're meant to be dropped.",
            "`EveryMistake` marks `contacts/orgs` as consumed, but only reads it. Remove the `.consuming`, or `Remove` the \
             space.",
        ]
    );
    Ok(())
}

thread_local! {
    /// Every row a builder of [`Regroup`] was handed on this thread, as the target and the row's key
    static HANDED: RefCell<Vec<(&'static str, String)>> = const { RefCell::new(Vec::new()) };
}

fn handed(target: &'static str, key: String) {
    HANDED.with_borrow_mut(|handed| handed.push((target, key)));
}

/// Notes split into the pinned and the rest, tags copied, and both rekeyed into one space of everything
#[derive(Migration)]
#[migration(group = contacts)]
pub struct Regroup {
    notes: Remove<NotesV2>,
    tags: Remove<Tags>,
    pinned: Add<NotesV2>,
    loose: Add<NotesV2>,
    labels: Add<Tags>,
    everything: Add<RkyvSpace<String, String>>,
}

impl Migration for Regroup {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            pinned: old.notes.filter_map(|key, note| {
                handed("pinned", format!("{key:?}"));
                Ok(note.pinned.then_some(note))
            }),
            loose: old.notes.filter_map(|key, note| {
                handed("loose", format!("{key:?}"));
                Ok((!note.pinned).then_some(note))
            }),
            labels: old.tags.map(|key, tag| {
                handed("labels", format!("{key:?}"));
                Ok(tag)
            }),
            everything: old
                .notes
                .rekey(|key, note| Ok((format!("note {} {}", key.contact, key.at), note.text)))
                .chain(old.tags.rekey(|key, tag| Ok((format!("tag {}", key.name), tag.label))))
                .on_collision(Collision::Fail),
        }
    }
}

#[test]
fn targets_with_the_same_sources_share_one_pass_and_others_scan_their_own() -> Result<()> {
    let notes = notes_v2(NOTES);
    let seeded = run_migration::<Regroup>()?
        .seed::<NotesV2>("contacts/notes", notes.clone())?
        .seed::<Tags>("contacts/tags", tags(7_000))?;
    take_scans();
    HANDED.take();
    let migrated = seeded.run()?;
    let scans = take_scans();
    assert_eq!(
        scans,
        BTreeMap::from([("contacts/notes", 2 * notes.len() as u64), ("contacts/tags", 2 * 7_000)]),
        "the split's pass, the copy's, and the pass of the target that reads both"
    );

    let handed = HANDED.take();
    let split: Vec<&(&str, String)> = handed.iter().filter(|(target, _)| *target != "labels").collect();
    let mut keys = notes.iter().map(|(key, _)| key.clone()).collect::<Vec<_>>();
    keys.sort();
    assert_eq!(split.len(), 2 * keys.len());
    for (pair, key) in split.chunks(2).zip(&keys) {
        let targets = [pair[0].0, pair[1].0];
        assert!(targets == ["pinned", "loose"] || targets == ["loose", "pinned"], "{pair:?}: each row goes to both");
        assert!(pair[0].1 == format!("{key:?}") && pair[1].1 == pair[0].1, "{pair:?}: before the next row, in key order");
    }

    let (pinned, loose): (Vec<_>, Vec<_>) = notes.iter().cloned().partition(|(_, note)| note.pinned);
    migrated.assert_rows::<NotesV2>("contacts/pinned", pinned)?;
    migrated.assert_rows::<NotesV2>("contacts/loose", loose)?;
    migrated.assert_rows::<Tags>("contacts/labels", tags(7_000))?;
    let everything = notes
        .iter()
        .map(|(key, note)| (format!("note {} {}", key.contact, key.at), note.text.clone()))
        .chain(tags(7_000).into_iter().map(|(key, tag)| (format!("tag {}", key.name), tag.label)));
    migrated.assert_rows::<RkyvSpace<String, String>>("contacts/everything", everything)?;
    audited(&migrated)
}

/// Where the schema puts each target of the split: the pinned in a tree of their own with today's settings, and the rest
/// nowhere, since a later migration renames them, so they're built in `shared`
fn todays() -> Dedicated {
    Dedicated::new(2 * 1024 * 1024).bloom_bits_per_key(12).uncompressed()
}

fn placed(name: &str) -> Option<Placement> {
    match name {
        "contacts/pinned" => Some(todays().into()),
        _ => None,
    }
}

#[test]
fn a_target_is_placed_as_the_schema_declares_it_or_in_shared_for_a_name_it_doesn_t_have() -> Result<()> {
    let notes = notes_v2(NOTES);
    let migrated = run_migration::<SplitPinnedNotes>()?
        .seed_placed::<NotesV2>("contacts/notes", dedicated(), notes.clone())?
        .placement(placed)
        .run()?;
    let meta = migrated.raw().meta()?;
    let (pinned, loose) = (&meta.spaces["contacts/pinned"], &meta.spaces["contacts/loose"]);
    assert_eq!(pinned.tree, format!("space#{}", pinned.id));
    assert_eq!(meta.trees[&pinned.tree], todays(), "created with the settings the schema gives today");
    assert_ne!(meta.trees[&pinned.tree], dedicated(), "not its source's");
    assert_eq!(loose.tree, "shared");
    let (pinned_rows, loose_rows): (Vec<_>, Vec<_>) = notes.into_iter().partition(|(_, note)| note.pinned);
    migrated.assert_rows::<NotesV2>("contacts/pinned", pinned_rows)?;
    migrated.assert_rows::<NotesV2>("contacts/loose", loose_rows)?;
    assert_freed(&migrated, &["contacts/notes"])?;
    audited(&migrated)
}

thread_local! {
    /// Where [`placed_at`] puts the contacts
    static PLACED_AT: RefCell<Placement> = const { RefCell::new(Placement::Shared) };
}

fn placed_at(name: &str) -> Option<Placement> {
    PLACED_AT.with_borrow(|placement| (name == "contacts/contacts").then(|| placement.clone()))
}

#[test]
fn a_changed_space_is_rebuilt_where_the_schema_puts_it_today_and_its_old_place_freed() -> Result<()> {
    for (from, to) in [
        (Placement::Dedicated(dedicated()), Placement::Dedicated(todays())),
        (Placement::Dedicated(dedicated()), Placement::Shared),
        (Placement::Shared, Placement::Dedicated(todays())),
        (Placement::Shared, Placement::Shared),
    ] {
        PLACED_AT.set(to.clone());
        let migrated = run_migration::<AddEmails>()?
            .seed_placed::<Contacts>("contacts/contacts", from.clone(), scattered(40_000).map(contact))?
            .seed::<Tags>("contacts/tags", tags(3_000))?
            .placement(placed_at)
            .run()?;
        let meta = migrated.raw().meta()?;
        let (old, new) = (&migrated.before().spaces["contacts/contacts"], &meta.spaces["contacts/contacts"]);
        match &to {
            Placement::Dedicated(settings) => {
                assert_eq!(new.tree, format!("space#{}", new.id), "{from:?} to {to:?}");
                assert_eq!(&meta.trees[&new.tree], settings, "{from:?} to {to:?}");
            }
            Placement::Shared => assert_eq!(new.tree, "shared", "{from:?} to {to:?}"),
        }
        assert_ne!(old.id, new.id, "{from:?} to {to:?}");
        assert_freed(&migrated, &["contacts/contacts"])?;
        let expected = (0..40_000).map(|id| {
            (
                ContactKeyV1 {
                    id,
                },
                ContactV2 {
                    name: format!("Contact {id}"),
                    email: None,
                },
            )
        });
        migrated.assert_rows::<ContactsV2>("contacts/contacts", expected)?;
        migrated.assert_rows::<Tags>("contacts/tags", tags(3_000))?;
        audited(&migrated)?;
    }
    Ok(())
}

fn noisy_notes(contacts: u32, offset: u32) -> Vec<(NoteKeyV1, NoteV2)> {
    (0..contacts)
        .flat_map(|contact| {
            (0..4u64).map(move |at| {
                let key = NoteKeyV1 {
                    contact: contact + offset,
                    at,
                };
                (
                    key,
                    NoteV2 {
                        text: noise(u64::from(contact + offset) * 4 + at, 232),
                        pinned: at == 0,
                    },
                )
            })
        })
        .collect()
}

/// Notes and their archive merged into one space
#[derive(Migration)]
#[migration(group = contacts)]
pub struct MergeArchive {
    notes: Remove<NotesV2>,
    archive: Remove<NotesV2>,
    merged: Add<NotesV2>,
}

impl Migration for MergeArchive {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            merged: old.notes.copy().chain(old.archive.copy()).on_collision(Collision::Fail),
        }
    }
}

/// The size the one room check of a run of `M` counted
fn room_counted<M: Migration>(run: MigrationRun<M>) -> Result<u64> {
    take_room_checks();
    run.run()?;
    let checks = take_room_checks();
    match checks[..] {
        [size] => Ok(size),
        _ => bail!("Migration `{}` checked room {} times: {checks:?}", M::DECLARATION.name, checks.len()),
    }
}

#[test]
fn the_free_space_check_counts_each_source_once_and_never_a_consumed_one() -> Result<()> {
    const CONTACTS: u32 = 25_000;
    let notes = || noisy_notes(CONTACTS, 0);
    let copied =
        room_counted(run_migration::<ArchiveNotes>()?.seed_placed::<NotesV2>("contacts/notes", dedicated(), notes())?)?;
    let split =
        room_counted(run_migration::<SplitPinnedNotes>()?.seed_placed::<NotesV2>("contacts/notes", dedicated(), notes())?)?;
    let merged = room_counted(
        run_migration::<MergeArchive>()?
            .seed_placed::<NotesV2>("contacts/notes", dedicated(), notes())?
            .seed_placed::<NotesV2>("contacts/archive", dedicated(), noisy_notes(CONTACTS, CONTACTS))?,
    )?;
    println!("copied {}, split in two {}, two merged {}", ByteSize(copied), ByteSize(split), ByteSize(merged));
    assert!(copied > 10_000_000, "the source is counted at about its size: {}", ByteSize(copied));
    let ratio = |size: u64| size as f64 / copied as f64;
    assert!((0.85..1.15).contains(&ratio(split)), "a split counts its one source once: {:.2}", ratio(split));
    assert!((1.7..2.3).contains(&ratio(merged)), "a merge counts each source: {:.2}", ratio(merged));

    let folded = room_counted(
        run_migration::<FoldNotes>()?
            .seed::<ContactsV2>("contacts/contacts", (0..CONTACTS).map(|id| contact_v2(id, CONTACTS)))?
            .seed_placed::<NotesV2>("contacts/notes", dedicated(), notes())?,
    )?;
    println!("folded {} of the notes' {}", ByteSize(folded), ByteSize(copied));
    assert!(folded * 4 < copied, "the consumed notes aren't counted: {} of {}", ByteSize(folded), ByteSize(copied));
    Ok(())
}

/// Each contact's notes counted into it, the notes then removed
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FoldNotes {
    notes: Remove<NotesV2>,
    contacts: Change<ContactsV2, ContactsV3>,
}

impl Migration for FoldNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old
                .contacts
                .map(|key, contact| {
                    let notes = u32::try_from(old.notes.iter_keys_prefixed(&NoTx, key.id).count())?;
                    Ok(ContactV3 {
                        name: contact.name,
                        email: contact.email,
                        org: None,
                        notes,
                    })
                })
                .consuming(&old.notes),
        }
    }
}

/// A dedicated source's rows that aren't flushed yet count too, as a shared one's always did. They counted as nothing.
#[test]
fn a_dedicated_source_s_rows_not_yet_flushed_count_toward_the_room_needed() -> Result<()> {
    let notes = noisy_notes(500, 0);
    let written: usize = notes.iter().map(|(_, note)| note.text.len()).sum();
    let counted = room_counted(run_migration::<ArchiveNotes>()?.seed_placed::<NotesV2>("contacts/notes", dedicated(), notes)?)?;
    assert!(counted >= written as u64, "{} counted of the {} written", ByteSize(counted), ByteSize(written as u64));
    Ok(())
}

#[test]
fn too_little_free_space_fails_before_any_write_naming_the_bytes() -> Result<()> {
    let seeded =
        run_migration::<SplitPinnedNotes>()?.seed_placed::<NotesV2>("contacts/notes", dedicated(), noisy_notes(10_000, 0))?;
    take_room_checks();
    let forced = force_free_space(4_096);
    let failed: Failed = seeded.failure()?;
    drop(forced);
    let [size] = take_room_checks()[..] else {
        bail!("the migration checked room once");
    };
    assert!(size > 1_000_000);
    assert_eq!(
        failed.error,
        format!(
            "Migration `SplitPinnedNotes` needs {} free to copy the {} its targets read, but `{}` has {}. Free some disk \
             space.",
            ByteSize(size + size / 2),
            ByteSize(size),
            failed.store.path().display(),
            ByteSize(4_096)
        )
    );
    assert_eq!(failed.written()?, ["meta: pre_migration_backup"], "nothing is reserved or built");
    assert_thrown_away(&failed)
}

/// A builder failing on a key of 300 bytes, which an error shows the start of
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FailOnALongKey {
    names: Change<RkyvSpace<String, u32>, RkyvSpace<String, u32>>,
}

impl Migration for FailOnALongKey {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            names: old.names.map(|name, count| match name.len() {
                300 => bail!("too long"),
                _ => Ok(count),
            }),
        }
    }
}

/// The split of [`SplitPinnedNotes`], whose loose notes fail on the contact `FAILING`'s first note
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FailOneTarget {
    notes: Remove<NotesV2>,
    pinned: Add<NotesV2>,
    loose: Add<NotesV2>,
}

const FAILING: u32 = 12_345;

impl Migration for FailOneTarget {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            pinned: old.notes.filter_map(|_, note| Ok(note.pinned.then_some(note))),
            loose: old.notes.filter_map(|key, note| match key.contact {
                FAILING => bail!("contact {FAILING}'s notes can't move"),
                _ => Ok((!note.pinned).then_some(note)),
            }),
        }
    }
}

/// Tags merged into the labels, whose merge fails
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FailAMerge {
    tags: Remove<Tags>,
    labels: Change<Tags, Tags>,
}

impl Migration for FailAMerge {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            labels: old
                .labels
                .copy()
                .chain(old.tags.copy())
                .on_collision(Collision::Merge(Box::new(|key, _, _| bail!("`{}` is both", key.name)))),
        }
    }
}

#[test]
fn errors_name_the_migration_the_target_the_source_and_the_key_in_hex() -> Result<()> {
    let long = "n".repeat(300);
    let names = (0..2_000).map(|n| (format!("name {n}"), n)).chain([(long.clone(), 1)]);
    let failed = run_migration::<FailOnALongKey>()?.seed::<RkyvSpace<String, u32>>("contacts/names", names)?.failure()?;
    let shown = hex::encode(&long.as_bytes()[..256]);
    assert_eq!(
        failed.error,
        format!(
            "migration `FailOnALongKey`, building `contacts/names` from `contacts/names`, at the key {shown}… (300 bytes): too \
             long"
        )
    );
    assert_thrown_away(&failed)?;

    let failed = run_migration::<FailOneTarget>()?
        .seed::<NotesV2>("contacts/notes", notes_v2(20_000))?
        .placement(placed)
        .failure()?;
    let reserved = failed.store.raw()?.meta()?.in_progress.expect("the targets were reserved").1;
    assert!(reserved.iter().any(|(id, tree)| *tree == format!("space#{id}")), "one target has a tree of its own");
    let first = notes_v2(20_000)
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| key.contact == FAILING)
        .min()
        .expect("it has notes");
    assert_eq!(
        failed.error,
        format!(
            "migration `FailOneTarget`, building `contacts/loose` from `contacts/notes`, at the key {FAILING:08x}{:016x}: \
             contact {FAILING}'s notes can't move",
            first.at
        )
    );
    assert_thrown_away(&failed)?;

    let failed = run_migration::<FailAMerge>()?
        .seed::<Tags>("contacts/labels", tags(10_000).into_iter().filter(|(key, _)| key.name != "tag 000004"))?
        .seed::<Tags>("contacts/tags", tags(10_000).into_iter().skip(3))?
        .failure()?;
    assert_eq!(
        failed.error,
        format!(
            "migration `FailAMerge`, building `contacts/labels` from `contacts/tags`, at the key {}00: `tag 000003` is both",
            hex::encode("tag 000003")
        )
    );
    assert_thrown_away(&failed)
}
