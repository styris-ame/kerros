//! Migrations as real stores meet them, and checks no reference could share a mistake with the engine: targets compared
//! byte for byte with bytes built by hand, neighbouring spaces at the ends of the key range, string keys with bytes the
//! key encoding escapes, values kept apart from their keys, a migration of three spaces failing in its last and run
//! again on the ids it handed back, a space moved to another group and converted at once, and a space only read chained
//! into a change

use std::cell::Cell;
use std::collections::BTreeMap;

use anyhow::{Result, bail};
use bytesize::ByteSize;
use kerros::prelude::*;
use kerros::testkit::probe::{take_room_checks, take_scans};
use kerros::testkit::world::*;
use kerros::testkit::{Timeline, assert_none, mismatches, run_migration};
use kerros::{Add, Change, Collision, Dedicated, Migration, NoTx, Placement, Read, Remove, RkyvSpace, Slice, StoreSpace};

use super::fields::CountWords;
use super::names::MoveOrgsAndNotes;
use super::*;

type Bytes = StoreSpace<u64, Slice>;

/// Every row's key mirrored across the key range and its value's bytes reversed
#[derive(Migration)]
#[migration(group = contacts)]
pub struct Mirror {
    raw: Change<Bytes, Bytes>,
}

impl Migration for Mirror {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            raw: old
                .raw
                .rekey(|key, value| Ok((u64::MAX - key, Slice::from(value.iter().rev().copied().collect::<Vec<u8>>()))))
                .on_collision(Collision::Fail),
        }
    }
}

/// Keys at both ends of the range and on byte boundaries, with values of every length from none up
fn edge_rows(salt: u8) -> Vec<(u64, Slice)> {
    let edges = [0, 1, 255, 256, 65_535, 1 << 32, u64::MAX / 2, u64::MAX - 1, u64::MAX];
    let spread = (1..2_000u64).map(|n| n.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    edges
        .into_iter()
        .chain(spread)
        .map(|key| {
            let length = (key % 40) as usize;
            let value: Vec<u8> = (0..length).map(|at| (at as u8).wrapping_mul(31) ^ salt ^ key as u8).collect();
            (key, Slice::from(value))
        })
        .collect()
}

/// `rows` as the store keeps them, built by hand: a `u64` key is its 8 bytes big-endian, and a value is its bytes
fn by_hand(rows: impl IntoIterator<Item = (u64, Vec<u8>)>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let rows: BTreeMap<Vec<u8>, Vec<u8>> = rows.into_iter().map(|(key, value)| (key.to_be_bytes().to_vec(), value)).collect();
    rows.into_iter().collect()
}

#[test]
fn a_target_s_stored_bytes_are_the_ones_built_by_hand_and_its_neighbours_never_bleed_in() -> Result<()> {
    let neighbour = |salt| edge_rows(salt).into_iter().take(12).collect::<Vec<_>>();
    let migrated = run_migration::<Mirror>()?
        .seed::<Bytes>("contacts/aa", neighbour(1))?
        .seed::<Bytes>("contacts/raw", edge_rows(2))?
        .seed::<Bytes>("contacts/zz", neighbour(3))?
        .run()?;
    let before = &migrated.before().spaces;
    let ids = [before["contacts/aa"].id, before["contacts/raw"].id, before["contacts/zz"].id];
    assert_eq!([ids[0] + 1, ids[1] + 1], [ids[1], ids[2]], "the three are neighbours in `shared`");
    let target = migrated.raw().meta()?.spaces["contacts/raw"].id;
    assert!(target > ids[2], "the target's fresh id {target} comes after them all");

    let mirrored = edge_rows(2).into_iter().map(|(key, value)| (u64::MAX - key, value.iter().rev().copied().collect()));
    let raw = migrated.raw();
    assert_eq!(raw.space_rows("contacts/raw")?, by_hand(mirrored), "the target, byte for byte");
    let as_seeded = |salt| by_hand(neighbour(salt).into_iter().map(|(key, value)| (key, value.to_vec())));
    assert_eq!(raw.space_rows("contacts/aa")?, as_seeded(1));
    assert_eq!(raw.space_rows("contacts/zz")?, as_seeded(3));
    let shared = raw.rows("shared")?;
    let mine = |id: u16| shared.iter().filter(|(key, _)| key.starts_with(&id.to_be_bytes())).count();
    assert_eq!([mine(ids[0]), mine(ids[1]), mine(ids[2]), mine(target)], [12, 0, 12, edge_rows(2).len()]);
    audited(&migrated)
}

/// Names that differ only in bytes the key encoding escapes, or where one is the start of another
const NAMES: [&str; 12] = ["", "\0", "\u{1}", "a", "a\0", "a\0b", "a\u{1}", "a\u{1}\u{1}", "ab", "a\u{ff}", "b", "\u{ff}"];

fn labels() -> Vec<(u32, String)> {
    (0..1_200).map(|id| (id, NAMES[id as usize % NAMES.len()].to_owned())).collect()
}

/// Labels indexed by kind and name, and by name alone with the first id that has it
#[derive(Migration)]
#[migration(group = contacts)]
pub struct IndexLabels {
    labels: Read<RkyvSpace<u32, String>>,
    by_label: Add<RkyvSpace<TagKeyV3, u32>>,
    by_name: Add<RkyvSpace<String, u32>>,
}

impl Migration for IndexLabels {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            by_label: old
                .labels
                .rekey(|id, name| {
                    Ok((
                        TagKeyV3 {
                            kind: (id % 3) as u8,
                            name,
                            scope: (id / 3) as u16,
                        },
                        id,
                    ))
                })
                .on_collision(Collision::Fail),
            by_name: old
                .labels
                .rekey(|id, name| Ok((name, id)))
                .on_collision(Collision::Merge(Box::new(|_, first, _| Ok(first)))),
        }
    }
}

/// Each label counted among the labels of its kind with exactly its name, read by a prefix of whole fields
#[derive(Migration)]
#[migration(group = contacts)]
pub struct CountLabels {
    by_label: Read<RkyvSpace<TagKeyV3, u32>>,
    labels: Change<RkyvSpace<u32, String>, RkyvSpace<u32, (String, u32)>>,
}

impl Migration for CountLabels {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            labels: old.labels.map(|id, name| {
                let count = old.by_label.iter_keys_prefixed(&NoTx, ((id % 3) as u8, name.as_str())).count();
                Ok((name, u32::try_from(count)?))
            }),
        }
    }
}

#[test]
fn string_keys_with_escaped_bytes_keep_their_order_and_prefixes_take_whole_names() -> Result<()> {
    let migrated = run_migration::<IndexLabels>()?.seed::<RkyvSpace<u32, String>>("contacts/labels", labels())?.run()?;
    let by_label = labels().into_iter().map(|(id, name)| {
        (
            TagKeyV3 {
                kind: (id % 3) as u8,
                name,
                scope: (id / 3) as u16,
            },
            id,
        )
    });
    migrated.assert_rows::<RkyvSpace<TagKeyV3, u32>>("contacts/by_label", by_label.clone())?;
    let mut by_name = BTreeMap::new();
    for (id, name) in labels() {
        by_name.entry(name).or_insert(id);
    }
    assert_eq!(by_name.len(), NAMES.len());
    migrated.assert_rows::<RkyvSpace<String, u32>>("contacts/by_name", by_name)?;
    let stored: Vec<Vec<u8>> = migrated.raw().space_rows("contacts/by_name")?.into_iter().map(|(key, _)| key).collect();
    let mut names: Vec<Vec<u8>> = NAMES.iter().map(|name| name.as_bytes().to_vec()).collect();
    names.sort();
    assert_eq!(stored, names, "a bare string key is stored as its bytes, in their order");
    audited(&migrated)?;

    let migrated = run_migration::<CountLabels>()?
        .seed::<RkyvSpace<u32, String>>("contacts/labels", labels())?
        .seed::<RkyvSpace<TagKeyV3, u32>>("contacts/by_label", by_label)?
        .run()?;
    let expected = labels().into_iter().map(|(id, name)| {
        let count = labels().into_iter().filter(|(other, other_name)| other % 3 == id % 3 && *other_name == name).count();
        (id, (name, count as u32))
    });
    migrated.assert_rows::<RkyvSpace<u32, (String, u32)>>("contacts/labels", expected)?;
    audited(&migrated)
}

thread_local! {
    /// Whether [`ThreeAtOnce`] fails on the organization `FAILING_ORG`
    static FAILING: Cell<bool> = const { Cell::new(false) };
}

const FAILING_ORG: u16 = 1_500;

/// Three spaces in two groups changed at once, each its own pass: contacts given an email, every note pinned, and
/// organizations' names in capitals, which can fail on one
#[derive(Migration)]
pub struct ThreeAtOnce {
    #[migration(space = "contacts/contacts", via = From)]
    contacts: Change<Contacts, ContactsV2>,
    #[migration(space = "contacts/notes")]
    notes: Change<NotesV2, NotesV2>,
    #[migration(space = "orgs/orgs")]
    orgs: Change<OrgsV2, OrgsV2>,
}

impl Migration for ThreeAtOnce {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            notes: old.notes.map(|_, note| {
                Ok(NoteV2 {
                    text: note.text,
                    pinned: true,
                })
            }),
            orgs: old.orgs.map(|key, org| {
                if FAILING.get() && key.id == FAILING_ORG {
                    bail!("org {FAILING_ORG} can't be renamed");
                }
                Ok(OrgV2 {
                    name: org.name.to_uppercase(),
                    region: org.region,
                })
            }),
        }
    }
}

fn notes_dedicated(name: &str) -> Option<Placement> {
    (name == "contacts/notes").then(|| dedicated().into())
}

#[test]
fn a_migration_failing_in_its_last_space_commits_none_and_its_rerun_builds_clean_on_the_ids_it_handed_back() -> Result<()> {
    let mut timeline = Timeline::new(notes_dedicated)?;
    let orgs: Vec<_> = (0..3_000).map(org_v2).collect();
    timeline.write::<Contacts>("contacts/contacts", (0..20_000).map(contact), [])?;
    timeline.write::<NotesV2>("contacts/notes", notes_v2(20_000), [])?;
    timeline.write::<OrgsV2>("orgs/orgs", orgs.clone(), [])?;
    let before = timeline.store().raw()?.meta()?;

    FAILING.set(true);
    let failed = timeline.migrate::<ThreeAtOnce>()?;
    FAILING.set(false);
    assert_eq!(
        failed,
        Err(format!(
            "migration `ThreeAtOnce`, building `orgs/orgs` from `orgs/orgs`, at the key {FAILING_ORG:04x}: org \
             {FAILING_ORG} can't be renamed"
        ))
    );
    let after = timeline.store().raw()?.meta()?;
    assert_eq!(after.spaces, before.spaces, "nothing is committed, though two of the three were built");
    assert_eq!(after.last_migration, None);
    let (_, reserved) = after.in_progress.expect("the attempt's targets are still to be thrown away");
    assert_eq!(reserved.len(), 3);

    assert_eq!(timeline.migrate::<ThreeAtOnce>()?, Ok(()), "the rerun, with the builder fixed");
    let raw = timeline.store().raw()?;
    let meta = raw.meta()?;
    let ids: Vec<(u16, String)> = ["contacts/contacts", "contacts/notes", "orgs/orgs"]
        .iter()
        .map(|name| (meta.spaces[*name].id, meta.spaces[*name].tree.clone()))
        .collect();
    assert_eq!(ids, reserved, "the rerun builds on the very ids the failed attempt handed back");

    let contacts = (0..20_000).map(|id| {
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
    let notes = notes_v2(20_000).into_iter().map(|(key, note)| {
        (
            key,
            NoteV2 {
                text: note.text,
                pinned: true,
            },
        )
    });
    let orgs = orgs.into_iter().map(|(key, org)| {
        (
            key,
            OrgV2 {
                name: org.name.to_uppercase(),
                region: org.region,
            },
        )
    });
    assert_none("contacts", &mismatches(raw.typed_rows::<ContactsV2>("contacts/contacts")?, contacts));
    assert_none("notes", &mismatches(raw.typed_rows::<NotesV2>("contacts/notes")?, notes));
    assert_none("orgs", &mismatches(raw.typed_rows::<OrgsV2>("orgs/orgs")?, orgs));
    let last = meta.last_migration.expect("the rerun is recorded");
    assert_eq!((last.name.as_str(), last.count), ("ThreeAtOnce", 1));
    assert_none("the audit", &raw.audit()?);
    Ok(())
}

/// Notes of about 6 KB, past the size `shared` keeps apart from its keys in blob files
fn long_notes(range: std::ops::Range<u32>) -> Vec<(NoteKeyV1, NoteV2)> {
    range
        .map(|n| {
            let text = format!("note {n} {}", noise(u64::from(n), 6_000 + n as usize % 500));
            (
                NoteKeyV1 {
                    contact: n / 4,
                    at: u64::from(n % 4),
                },
                NoteV2 {
                    text,
                    pinned: n % 3 == 0,
                },
            )
        })
        .collect()
}

/// Notes merged with their archive, a note in both keeping both texts
#[derive(Migration)]
#[migration(group = contacts)]
pub struct MergeLongNotes {
    notes: Change<NotesV2, NotesV2>,
    archive: Remove<NotesV2>,
}

impl Migration for MergeLongNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            notes: old.notes.copy().chain(old.archive.copy()).on_collision(Collision::Merge(Box::new(|_, first, second| {
                Ok(NoteV2 {
                    text: format!("{}\n{}", first.text, second.text),
                    pinned: first.pinned || second.pinned,
                })
            }))),
        }
    }
}

#[test]
fn values_kept_apart_from_their_keys_come_through_a_conversion_a_merge_and_a_rename_whole() -> Result<()> {
    let notes = long_notes(0..3_000);
    let written: u64 = notes.iter().map(|(_, note)| note.text.len() as u64).sum();
    take_room_checks();
    let migrated = run_migration::<CountWords>()?.seed::<NotesV2>("contacts/notes", notes.clone())?.run()?;
    let counted = take_room_checks()[0];
    assert!(
        counted >= written,
        "the room needed counts the values in blob files: {} of {}",
        ByteSize(counted),
        ByteSize(written)
    );
    let expected = notes.iter().map(|(key, note)| {
        (
            key.clone(),
            NoteV3 {
                text: note.text.clone(),
                pinned: note.pinned,
                words: 3,
            },
        )
    });
    migrated.assert_rows::<NotesV3>("contacts/notes", expected)?;
    audited(&migrated)?;

    let archive = long_notes(1_500..4_500);
    let migrated = run_migration::<MergeLongNotes>()?
        .seed::<NotesV2>("contacts/notes", notes.clone())?
        .seed::<NotesV2>("contacts/archive", archive.clone())?
        .run()?;
    let mut merged: BTreeMap<NoteKeyV1, NoteV2> = notes.iter().cloned().collect();
    for (key, note) in archive {
        match merged.get_mut(&key) {
            Some(first) => {
                first.text = format!("{}\n{}", first.text, note.text);
                first.pinned |= note.pinned;
            }
            None => {
                merged.insert(key, note);
            }
        }
    }
    assert!(merged.values().filter(|note| note.text.len() > 12_000).count() == 1_500);
    migrated.assert_rows::<NotesV2>("contacts/notes", merged)?;
    audited(&migrated)?;

    let migrated = run_migration::<MoveOrgsAndNotes>()?.seed::<NotesV2>("contacts/notes", notes.clone())?.run()?;
    migrated.assert_rows::<NotesV2>("people/notes", notes)?;
    audited(&migrated)
}

/// Notes moved into another group and given their word counts in one migration, the empty ones left behind
#[derive(Migration)]
pub struct MoveAndCount {
    #[migration(space = "contacts/notes")]
    notes: Remove<NotesV2>,
    #[migration(space = "people/notes")]
    counted: Add<NotesV3>,
}

impl Migration for MoveAndCount {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            counted: old.notes.filter_map(|_, note| {
                let words = note.text.split_whitespace().count() as u32;
                Ok((words > 0).then_some(NoteV3 {
                    text: note.text,
                    pinned: note.pinned,
                    words,
                }))
            }),
        }
    }
}

fn people_notes(name: &str) -> Option<Placement> {
    (name == "people/notes").then(|| Dedicated::new(4 * 1024 * 1024).no_filters().into())
}

#[test]
fn a_space_moved_to_another_group_and_converted_at_once_lands_there_whole() -> Result<()> {
    let mut notes = notes_v2(30_000);
    for (_, note) in notes.iter_mut().step_by(17) {
        note.text.clear();
    }
    let migrated = run_migration::<MoveAndCount>()?
        .seed_placed::<NotesV2>("contacts/notes", dedicated(), notes.clone())?
        .placement(people_notes)
        .run()?;
    let expected = notes.into_iter().filter(|(_, note)| !note.text.is_empty()).map(|(key, note)| {
        let words = note.text.split(' ').count() as u32;
        (
            key,
            NoteV3 {
                text: note.text,
                pinned: note.pinned,
                words,
            },
        )
    });
    migrated.assert_rows::<NotesV3>("people/notes", expected)?;
    assert_eq!(migrated.spaces(), ["people/notes"]);
    let meta = migrated.raw().meta()?;
    let tree = &meta.spaces["people/notes"].tree;
    assert_eq!(meta.trees.get(tree), Some(&Dedicated::new(4 * 1024 * 1024).no_filters()));
    assert_freed(&migrated, &["contacts/notes"])?;
    audited(&migrated)
}

/// Contacts restored from an archive the migration only reads, a contact in both keeping its current row
#[derive(Migration)]
#[migration(group = contacts)]
pub struct RestoreFromArchive {
    archive: Read<Contacts>,
    contacts: Change<Contacts, Contacts>,
}

impl Migration for RestoreFromArchive {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old
                .contacts
                .copy()
                .chain(old.archive.copy())
                .on_collision(Collision::Merge(Box::new(|_, current, _| Ok(current)))),
        }
    }
}

#[test]
fn a_space_only_read_can_be_chained_into_a_change_and_is_left_as_it_was() -> Result<()> {
    let current: Vec<_> = (0..20_000).filter(|id| id % 3 != 0).map(contact).collect();
    let archive: Vec<_> = (0..30_000)
        .map(|id| {
            (
                ContactKeyV1 {
                    id,
                },
                ContactV1 {
                    name: format!("Archived {id}"),
                },
            )
        })
        .collect();
    take_scans();
    let migrated = run_migration::<RestoreFromArchive>()?
        .seed::<Contacts>("contacts/contacts", current.clone())?
        .seed::<Contacts>("contacts/archive", archive.clone())?
        .run()?;
    assert_eq!(take_scans(), BTreeMap::from([("contacts/archive", 30_000), ("contacts/contacts", current.len() as u64)]));
    let mut restored: BTreeMap<ContactKeyV1, ContactV1> = archive.iter().cloned().collect();
    restored.extend(current);
    migrated.assert_rows::<Contacts>("contacts/contacts", restored)?;
    migrated.assert_rows::<Contacts>("contacts/archive", archive)?;
    assert_eq!(migrated.raw().meta()?.spaces["contacts/archive"], migrated.before().spaces["contacts/archive"]);
    audited(&migrated)
}
