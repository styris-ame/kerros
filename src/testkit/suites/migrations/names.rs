//! Migrations that rename, remove, discard or fold spaces: renames within a group, into another and of a whole group,
//! `Remove` and `Discard`, a space started over as a new type, and a space folded into another's rows with `.consuming`

use std::collections::BTreeMap;

use anyhow::Result;
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::probe::{take_room_checks, take_scans};
use kerros::testkit::world::*;
use kerros::testkit::{TempStore, assert_none, run_migration};
use kerros::{Add, Change, Discard, Migration, NoTx, Remove, Rename, RkyvSpace, Schema, SpaceGroup};

use super::*;

/// Organizations renamed within the group, and notes moved into another
#[derive(Migration)]
#[migration(group = contacts)]
pub struct MoveOrgsAndNotes {
    #[migration(to = "organizations")]
    orgs: Rename<OrgsV2>,
    #[migration(to = "people/notes")]
    notes: Rename<NotesV2>,
}

fn orgs() -> Vec<(OrgKeyV1, OrgV2)> {
    (0..20_000).map(org_v2).collect()
}

#[test]
fn a_rename_moves_the_entry_and_reads_no_row() -> Result<()> {
    let notes = notes_v2(30_000);
    let seeded = run_migration::<MoveOrgsAndNotes>()?.seed::<OrgsV2>("contacts/orgs", orgs())?.seed_placed::<NotesV2>(
        "contacts/notes",
        dedicated(),
        notes.clone(),
    )?;
    take_scans();
    take_room_checks();
    let migrated = seeded.run()?;
    assert_eq!(take_scans(), BTreeMap::new(), "a rename reads no row");
    assert_eq!(take_room_checks(), [0], "and needs no room");

    let (before, after) = (&migrated.before().spaces, migrated.raw().meta()?.spaces);
    assert_eq!(after.keys().collect::<Vec<_>>(), ["contacts/organizations", "people/notes"]);
    assert_eq!(after["contacts/organizations"], before["contacts/orgs"], "the same id, tree and type");
    assert_eq!(after["people/notes"], before["contacts/notes"], "a dedicated tree moves with its entry");
    assert!(migrated.raw().exists(&after["people/notes"].tree));
    migrated.assert_rows::<OrgsV2>("contacts/organizations", orgs())?;
    migrated.assert_rows::<NotesV2>("people/notes", notes)?;
    audited(&migrated)
}

/// The whole `contacts` group renamed `people`, with a `Rename` per space
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ContactsToPeople {
    #[migration(to = "people/contacts")]
    contacts: Rename<ContactsV2>,
    #[migration(to = "people/notes")]
    notes: Rename<NotesV2>,
    #[migration(to = "people/tags")]
    tags: Rename<Tags>,
    #[migration(to = "people/memberships")]
    memberships: Rename<RkyvSpace<ContactKeyV1, u16>>,
}

#[test]
fn a_whole_group_is_renamed_with_a_rename_per_space() -> Result<()> {
    const COUNT: u32 = 30_000;
    let contacts = || (0..COUNT).map(|id| contact_v2(id, COUNT));
    let tags = || {
        (0..5_000).map(|n| {
            (
                TagKeyV1 {
                    name: format!("{n}"),
                },
                TagV1 {
                    label: format!("Tag {n}"),
                },
            )
        })
    };
    let memberships = || {
        (0..COUNT).map(|id| {
            (
                ContactKeyV1 {
                    id,
                },
                (id % 900) as u16,
            )
        })
    };
    let migrated = run_migration::<ContactsToPeople>()?
        .seed::<ContactsV2>("contacts/contacts", contacts())?
        .seed_placed::<NotesV2>("contacts/notes", dedicated(), notes_v2(COUNT))?
        .seed::<Tags>("contacts/tags", tags())?
        .seed::<RkyvSpace<ContactKeyV1, u16>>("contacts/memberships", memberships())?
        .seed::<OrgsV2>("orgs/orgs", orgs())?
        .run()?;
    let names = ["orgs/orgs", "people/contacts", "people/memberships", "people/notes", "people/tags"];
    assert_eq!(migrated.spaces(), names);
    let (before, after) = (&migrated.before().spaces, migrated.raw().meta()?.spaces);
    for name in &names[1..] {
        let old = name.replace("people/", "contacts/");
        assert_eq!(after[*name], before[&old], "`{old}` keeps its entry under its new name");
    }
    migrated.assert_rows::<ContactsV2>("people/contacts", contacts())?;
    migrated.assert_rows::<NotesV2>("people/notes", notes_v2(COUNT))?;
    migrated.assert_rows::<Tags>("people/tags", tags())?;
    migrated.assert_rows::<RkyvSpace<ContactKeyV1, u16>>("people/memberships", memberships())?;
    migrated.assert_rows::<OrgsV2>("orgs/orgs", orgs())?;
    audited(&migrated)
}

/// Notes archived: removed, and every row copied into the archive
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ArchiveNotes {
    notes: Remove<NotesV2>,
    archived: Add<NotesV2>,
}

impl Migration for ArchiveNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            archived: old.notes.copy(),
        }
    }
}

#[test]
fn a_removed_space_s_rows_go_where_its_builder_puts_them_and_its_tree_goes() -> Result<()> {
    let notes = notes_v2(40_000);
    let migrated =
        run_migration::<ArchiveNotes>()?.seed_placed::<NotesV2>("contacts/notes", dedicated(), notes.clone())?.run()?;
    migrated.assert_rows::<NotesV2>("contacts/archived", notes)?;
    assert_eq!(migrated.spaces(), ["contacts/archived"]);
    assert_freed(&migrated, &["contacts/notes"])?;
    audited(&migrated)
}

/// Tags and notes dropped on purpose
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropTagsAndNotes {
    tags: Discard<Tags>,
    notes: Discard<NotesV2>,
}

#[test]
fn a_discarded_space_is_dropped_rows_and_all_wherever_it_lived() -> Result<()> {
    const COUNT: u32 = 40_000;
    let tags = (0..20_000).map(|n| {
        (
            TagKeyV1 {
                name: format!("{n}"),
            },
            TagV1 {
                label: format!("Tag {n}"),
            },
        )
    });
    take_scans();
    let migrated = run_migration::<DropTagsAndNotes>()?
        .seed::<Tags>("contacts/tags", tags)?
        .seed_placed::<NotesV2>("contacts/notes", dedicated(), notes_v2(COUNT))?
        .seed::<ContactsV2>("contacts/contacts", (0..COUNT).map(|id| contact_v2(id, COUNT)))?
        .run()?;
    assert_eq!(take_scans(), BTreeMap::new(), "a discard reads no row");
    assert_eq!(migrated.spaces(), ["contacts/contacts"]);
    assert_freed(&migrated, &["contacts/tags", "contacts/notes"])?;
    migrated.assert_rows::<ContactsV2>("contacts/contacts", (0..COUNT).map(|id| contact_v2(id, COUNT)))?;
    assert_eq!(migrated.raw().meta()?.spaces["contacts/contacts"], migrated.before().spaces["contacts/contacts"]);
    audited(&migrated)
}

/// Tags started over: discarded, to be declared again as another type
#[derive(Migration)]
#[migration(group = contacts)]
pub struct StartTagsOver {
    tags: Discard<Tags>,
}

#[derive(SpaceGroup)]
pub struct TagsStartedOver {
    pub contacts: ContactsV2,
    pub tags: TagsV2,
}

/// The schema after [`StartTagsOver`], which declares `contacts/tags` again with another type
#[derive(Schema)]
#[schema(migrations = [StartTagsOver])]
pub struct StartedOver {
    pub contacts: TagsStartedOver,
}

#[test]
fn a_space_discarded_and_declared_again_starts_over_empty_as_its_new_type() -> Result<()> {
    const COUNT: u32 = 20_000;
    let tags = (0..20_000).map(|n| {
        (
            TagKeyV1 {
                name: format!("{n}"),
            },
            TagV1 {
                label: format!("Tag {n}"),
            },
        )
    });
    let migrated = run_migration::<StartTagsOver>()?
        .seed::<Tags>("contacts/tags", tags)?
        .seed::<ContactsV2>("contacts/contacts", (0..COUNT).map(|id| contact_v2(id, COUNT)))?
        .run()?;
    assert_eq!(migrated.spaces(), ["contacts/contacts"]);
    assert_freed(&migrated, &["contacts/tags"])?;
    let store: TempStore = migrated.close();

    let started_over = TagKeyV2 {
        kind: 3,
        name: "new".to_owned(),
    };
    store.with::<StartedOver, _>(|database| {
        let spaces = &database.contacts;
        assert_eq!(spaces.tags.len(&NoTx)?, 0, "the new type starts empty");
        assert_eq!(spaces.contacts.len(&NoTx)?, COUNT as usize);
        let mut tx = database.write_tx()?;
        spaces.tags.insert(
            &mut tx,
            &started_over,
            TagV2 {
                label: "New".to_owned(),
                color: 7,
            },
        )?;
        tx.commit()??;
        Ok(())
    })?;
    let tags = store.with::<StartedOver, _>(|database| {
        let tags: Vec<(TagKeyV2, TagV2)> = kerros::testkit::rows(&database.contacts.tags)?;
        Ok(tags)
    })?;
    assert_eq!(
        tags,
        [(
            started_over,
            TagV2 {
                label: "New".to_owned(),
                color: 7
            }
        )]
    );
    assert_none("the audit after it's declared again", &store.audit()?);
    Ok(())
}

/// Contact pins folded into their users from another group, read by each user's prefix in the order they were pinned
#[derive(Migration)]
#[migration(group = users)]
pub struct PinsIntoUsers {
    users: Change<Users, UsersV2>,
    #[migration(space = "contacts/pins")]
    pins: Remove<Pins>,
}

impl Migration for PinsIntoUsers {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old
                .users
                .map(|key, user| {
                    let mut pinned = Vec::new();
                    for pin in old.pins.iter_prefixed(&NoTx, key.id) {
                        let (pin, at) = pin?;
                        pinned.push((at.deserialize()?, pin.get().contact));
                    }
                    pinned.sort_unstable();
                    Ok(UserV2 {
                        name: user.name,
                        pinned: pinned.into_iter().map(|(_, contact)| contact).collect(),
                    })
                })
                .consuming(&old.pins),
        }
    }
}

/// The users below `users`
fn users(users: u32) -> Vec<(UserKeyV1, UserV1)> {
    (0..users)
        .map(|id| {
            (
                UserKeyV1 {
                    id,
                },
                UserV1 {
                    name: format!("User {id}"),
                },
            )
        })
        .collect()
}

/// The pins of the users below `users`: the user `id` pinned `id % 6` contacts, in reverse order of their keys. The 200
/// users past the last are gone, and their pins with them, which a fold never looks up.
fn pins(users: u32) -> Vec<(PinKeyV1, u32)> {
    (0..users + 200)
        .flat_map(|user| {
            let count = user % 6;
            (0..count).map(move |at| {
                (
                    PinKeyV1 {
                        user,
                        contact: (user * 7 + at * 13) % 50_000,
                    },
                    count - 1 - at,
                )
            })
        })
        .collect()
}

fn check_fold(count: u32) -> Result<()> {
    let (rows, pins) = (users(count), pins(count));
    take_scans();
    let migrated = run_migration::<PinsIntoUsers>()?
        .seed::<Users>("users/users", rows.clone())?
        .seed::<Pins>("contacts/pins", pins.clone())?
        .run()?;
    assert_eq!(take_scans(), BTreeMap::from([("users/users", u64::from(count))]), "`.consuming` adds no scan");

    let mut pinned: BTreeMap<u32, Vec<(u32, u32)>> = BTreeMap::new();
    for (key, at) in &pins {
        pinned.entry(key.user).or_default().push((*at, key.contact));
    }
    let expected = rows.into_iter().map(|(key, user)| {
        let mut pins = pinned.remove(&key.id).unwrap_or_default();
        pins.sort();
        (
            key,
            UserV2 {
                name: user.name,
                pinned: pins.into_iter().map(|(_, contact)| contact).collect(),
            },
        )
    });
    migrated.assert_rows::<UsersV2>("users/users", expected)?;
    assert!(pinned.keys().all(|user| *user >= count), "only the gone users' pins are left out");
    assert_eq!(migrated.spaces(), ["users/users"], "the pins are removed");
    assert_freed(&migrated, &["contacts/pins"])?;
    let shared = migrated.raw().rows("shared")?.len();
    assert_eq!(shared, count as usize, "`shared` holds the users and nothing else, no pin of a gone user included");
    audited(&migrated)
}

#[test]
fn a_space_folded_into_another_s_field_with_consuming_is_removed_and_its_unread_rows_dropped() -> Result<()> {
    check_fold(30_000)
}

#[test]
#[ignore = "stress"]
fn stress_a_fold_of_a_million_users_pins() -> Result<()> {
    check_fold(1_000_000)
}
