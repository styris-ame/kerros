//! Migrations that change values under the same keys: a new field with a default, a conversion that can fail, a field
//! from another space or from many rows, a fix-up, and dropping rows, each checked row by row against a reference

use anyhow::{Result, bail};
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::world::*;
use kerros::testkit::{assert_none, run_migration};
use kerros::{Change, Migration, NoTx, Read, RkyvSpace};

use super::*;

/// A note's words counted, failing on an empty note
#[derive(Migration)]
#[migration(group = contacts)]
pub struct CountWords {
    #[migration(via = TryFrom)]
    notes: Change<NotesV2, NotesV3>,
}

/// Each contact's organization joined in: its id from the contact's membership in the same group, and its name from
/// the organization in another group
#[derive(Migration)]
#[migration(group = contacts)]
pub struct JoinOrgs {
    memberships: Read<RkyvSpace<ContactKeyV1, u16>>,
    #[migration(space = "orgs/orgs")]
    orgs: Read<OrgsV2>,
    contacts: Change<ContactsV2, ContactsV3>,
}

impl Migration for JoinOrgs {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|key, contact| {
                let org = match old.memberships.get(&NoTx, &key)? {
                    Some(org) => {
                        let id = org.deserialize()?;
                        let org = old.orgs.get(
                            &NoTx,
                            OrgKeyV1 {
                                id,
                            },
                        )?;
                        org.map(|org| org.deserialize().map(|org| (id, org))).transpose()?
                    }
                    None => None,
                };
                let name = match &org {
                    Some((_, org)) => format!("{} of {}", contact.name, org.name),
                    None => contact.name,
                };
                Ok(ContactV3 {
                    name,
                    email: contact.email,
                    org: org.map(|(id, _)| u32::from(id)),
                    notes: 0,
                })
            }),
        }
    }
}

/// Each contact's notes counted by a prefix count, and its pinned ones by a prefix scan of their values
#[derive(Migration)]
#[migration(group = contacts)]
pub struct CountNotes {
    notes: Read<NotesV2>,
    contacts: Change<ContactsV2, ContactsV3>,
}

impl Migration for CountNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|key, contact| {
                let notes = old.notes.iter_keys_prefixed(&NoTx, key.id).count();
                let mut pinned = 0;
                for note in old.notes.iter_values_prefixed(&NoTx, key.id) {
                    pinned += u32::from(note?.deserialize()?.pinned);
                }
                let notes = u32::try_from(notes)?;
                Ok(ContactV3 {
                    name: contact.name,
                    email: contact.email,
                    org: Some(pinned),
                    notes,
                })
            }),
        }
    }
}

/// Names trimmed and their runs of spaces closed up, as a fix-up of bad data to the same type
#[derive(Migration)]
#[migration(group = contacts)]
pub struct TidyNames {
    contacts: Change<Contacts, Contacts>,
}

impl Migration for TidyNames {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|_, contact| {
                Ok(ContactV1 {
                    name: contact.name.split_whitespace().collect::<Vec<_>>().join(" "),
                })
            }),
        }
    }
}

/// Contacts with no email dropped
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropUnreachable {
    contacts: Change<ContactsV2, ContactsV2>,
}

impl Migration for DropUnreachable {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.filter_map(|_, contact| Ok(contact.email.is_some().then_some(contact))),
        }
    }
}

/// Every note dropped, which a `filter_map` keeping nothing says plainly enough
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropEveryNote {
    notes: Change<NotesV2, NotesV2>,
}

impl Migration for DropEveryNote {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            notes: old.notes.filter_map(|_, _| Ok(None)),
        }
    }
}

/// A builder that fails on the contact `FAILING`, so a failure is seen where the builder gave it
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FailOnOne {
    contacts: Change<Contacts, Contacts>,
}

const FAILING: u32 = 31_337;

impl Migration for FailOnOne {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|key, contact| match key.id {
                FAILING => bail!("`{}` can't be tidied", contact.name),
                _ => Ok(contact),
            }),
        }
    }
}

const CONTACTS: u32 = 40_000;

fn tags(count: u32) -> Vec<(TagKeyV1, TagV1)> {
    (0..count)
        .map(|n| {
            (
                TagKeyV1 {
                    name: format!("tag {n:05}"),
                },
                TagV1 {
                    label: format!("Tag {n}"),
                },
            )
        })
        .collect()
}

#[test]
fn a_new_field_with_a_default_converts_every_row_under_its_key_and_leaves_the_rest() -> Result<()> {
    let migrated = run_migration::<AddEmails>()?
        .seed::<Contacts>("contacts/contacts", scattered(CONTACTS).map(contact))?
        .seed::<Tags>("contacts/tags", tags(3_000))?
        .run()?;
    let expected = (0..CONTACTS).map(|id| {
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
    assert_eq!(migrated.spaces(), ["contacts/contacts", "contacts/tags"]);

    let (before, after) = (&migrated.before().spaces, migrated.raw().meta()?.spaces);
    assert_ne!(after["contacts/contacts"].id, before["contacts/contacts"].id, "rebuilt under a fresh id");
    assert_eq!(after["contacts/contacts"].hash, <ContactsV2 as kerros::SpaceType>::HASH);
    assert_eq!(after["contacts/tags"], before["contacts/tags"], "a space it doesn't name keeps its entry");
    let last = migrated.raw().meta()?.last_migration.expect("the migration is recorded");
    assert_eq!((last.name.as_str(), last.count), ("AddEmails", 1));
    audited(&migrated)
}

#[test]
fn a_conversion_that_can_fail_converts_every_row_that_converts() -> Result<()> {
    let notes = notes_v2(CONTACTS);
    let migrated = run_migration::<CountWords>()?.seed::<NotesV2>("contacts/notes", notes.clone())?.run()?;
    let expected = notes.into_iter().map(|(key, note)| {
        let words = note.text.split(' ').filter(|word| !word.is_empty()).count() as u32;
        (
            key,
            NoteV3 {
                text: note.text,
                pinned: note.pinned,
                words,
            },
        )
    });
    migrated.assert_rows::<NotesV3>("contacts/notes", expected)?;
    audited(&migrated)
}

#[test]
fn a_failed_conversion_fails_the_migration_naming_the_key_and_commits_nothing() -> Result<()> {
    let mut notes = notes_v2(CONTACTS);
    let bad = notes.len() * 2 / 3;
    notes[bad].1.text.clear();
    let NoteKeyV1 {
        contact,
        at,
    } = notes[bad].0;
    let failed = run_migration::<CountWords>()?.seed::<NotesV2>("contacts/notes", notes)?.failure()?;
    assert_eq!(
        failed.error,
        format!(
            "migration `CountWords`, building `contacts/notes` from `contacts/notes`, at the key {contact:08x}{at:016x}: A \
             note can't be empty"
        )
    );
    assert_thrown_away(&failed)
}

#[test]
fn a_builder_that_fails_names_the_migration_the_space_and_the_key_and_commits_nothing() -> Result<()> {
    let failed = run_migration::<FailOnOne>()?
        .seed::<Contacts>("contacts/contacts", scattered(CONTACTS).map(contact))?
        .failure()?;
    assert_eq!(
        failed.error,
        format!(
            "migration `FailOnOne`, building `contacts/contacts` from `contacts/contacts`, at the key {FAILING:08x}: \
             `Contact {FAILING}` can't be tidied"
        )
    );
    assert_thrown_away(&failed)
}

/// Contacts each a member of an organization or none, some of them one that's gone
fn memberships() -> Vec<(ContactKeyV1, u16)> {
    (0..CONTACTS)
        .filter(|id| id % 4 != 0)
        .map(|id| {
            (
                ContactKeyV1 {
                    id,
                },
                (id % 6_000) as u16,
            )
        })
        .collect()
}

#[test]
fn a_field_from_another_space_reads_it_by_key_in_its_own_group_and_by_full_name_in_another() -> Result<()> {
    let orgs: Vec<_> = (0..5_000).map(org_v2).collect();
    let migrated = run_migration::<JoinOrgs>()?
        .seed::<ContactsV2>("contacts/contacts", scattered(CONTACTS).map(|id| contact_v2(id, CONTACTS)))?
        .seed::<RkyvSpace<ContactKeyV1, u16>>("contacts/memberships", memberships())?
        .seed::<OrgsV2>("orgs/orgs", orgs.clone())?
        .run()?;

    let orgs: std::collections::BTreeMap<u16, OrgV2> = orgs.into_iter().map(|(key, org)| (key.id, org)).collect();
    let expected = (0..CONTACTS).map(|id| {
        let (key, contact) = contact_v2(id, CONTACTS);
        let org = (id % 4 != 0).then_some((id % 6_000) as u16).filter(|org| orgs.contains_key(org));
        let name = match org {
            Some(org) => format!("Contact {id} of {}", orgs[&org].name),
            None => format!("Contact {id}"),
        };
        (
            key,
            ContactV3 {
                name,
                email: contact.email,
                org: org.map(u32::from),
                notes: 0,
            },
        )
    });
    migrated.assert_rows::<ContactsV3>("contacts/contacts", expected)?;
    migrated.assert_rows::<RkyvSpace<ContactKeyV1, u16>>("contacts/memberships", memberships())?;
    migrated.assert_rows::<OrgsV2>(
        "orgs/orgs",
        orgs.into_iter().map(|(id, org)| {
            (
                OrgKeyV1 {
                    id,
                },
                org,
            )
        }),
    )?;
    let (before, after) = (&migrated.before().spaces, migrated.raw().meta()?.spaces);
    assert_eq!(after["orgs/orgs"], before["orgs/orgs"], "a space it only reads keeps its entry");
    audited(&migrated)
}

#[test]
fn aggregates_count_a_prefix_and_scan_its_values() -> Result<()> {
    let notes = notes_v2(CONTACTS);
    let migrated = run_migration::<CountNotes>()?
        .seed::<ContactsV2>("contacts/contacts", scattered(CONTACTS).map(|id| contact_v2(id, CONTACTS)))?
        .seed::<NotesV2>("contacts/notes", notes.clone())?
        .run()?;

    let mut counts = std::collections::BTreeMap::<u32, (u32, u32)>::new();
    for (key, note) in &notes {
        let count = counts.entry(key.contact).or_default();
        count.0 += 1;
        count.1 += u32::from(note.pinned);
    }
    let expected = (0..CONTACTS).map(|id| {
        let (key, contact) = contact_v2(id, CONTACTS);
        let (notes, pinned) = counts.get(&id).copied().unwrap_or_default();
        assert_eq!(notes, id % 7, "the reference's own notes");
        (
            key,
            ContactV3 {
                name: contact.name,
                email: contact.email,
                org: Some(pinned),
                notes,
            },
        )
    });
    migrated.assert_rows::<ContactsV3>("contacts/contacts", expected)?;
    migrated.assert_rows::<NotesV2>("contacts/notes", notes)?;
    audited(&migrated)
}

#[test]
fn a_fix_up_rewrites_rows_as_the_same_type() -> Result<()> {
    let messy = |id: u32| {
        let name = match id % 4 {
            0 => format!("  Contact   {id} "),
            1 => format!("Contact\t{id}"),
            2 => format!("Contact {id}"),
            _ => format!(" Contact  {id}  Junior "),
        };
        (
            ContactKeyV1 {
                id,
            },
            ContactV1 {
                name,
            },
        )
    };
    let migrated = run_migration::<TidyNames>()?.seed::<Contacts>("contacts/contacts", scattered(CONTACTS).map(messy))?.run()?;
    let expected = (0..CONTACTS).map(|id| {
        let name = match id % 4 {
            3 => format!("Contact {id} Junior"),
            _ => format!("Contact {id}"),
        };
        (
            ContactKeyV1 {
                id,
            },
            ContactV1 {
                name,
            },
        )
    });
    migrated.assert_rows::<Contacts>("contacts/contacts", expected)?;
    let (before, after) = (&migrated.before().spaces, migrated.raw().meta()?.spaces);
    assert_ne!(after["contacts/contacts"].id, before["contacts/contacts"].id, "even to the same type it's rebuilt");
    assert_eq!(after["contacts/contacts"].hash, before["contacts/contacts"].hash);
    audited(&migrated)
}

#[test]
fn filter_map_drops_the_rows_it_gives_none_for() -> Result<()> {
    let migrated = run_migration::<DropUnreachable>()?
        .seed::<ContactsV2>("contacts/contacts", scattered(CONTACTS).map(|id| contact_v2(id, CONTACTS)))?
        .run()?;
    let expected = (0..CONTACTS).filter(|id| id % 3 != 0).map(|id| contact_v2(id, CONTACTS));
    migrated.assert_rows::<ContactsV2>("contacts/contacts", expected)?;
    audited(&migrated)
}

#[test]
fn filter_map_keeping_nothing_leaves_the_space_there_and_empty() -> Result<()> {
    let migrated = run_migration::<DropEveryNote>()?.seed::<NotesV2>("contacts/notes", notes_v2(CONTACTS))?.run()?;
    migrated.assert_rows::<NotesV2>("contacts/notes", [])?;
    assert_eq!(migrated.spaces(), ["contacts/notes"], "the space is still declared, with no rows");
    assert_none("the audit after the migration", &migrated.audit()?);
    let shared = migrated.raw().rows("shared")?;
    assert!(shared.is_empty(), "no row of the old notes is left in `shared`: {} are", shared.len());
    Ok(())
}
