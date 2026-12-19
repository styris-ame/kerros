//! Migrations that reshape spaces: splits into 2 and 17, merges under every collision rule, normalizing and
//! denormalizing, rekeys that collide, dedupes, and references fixed after a rekey, each against a reference

use std::cell::RefCell;
use std::collections::BTreeMap;

use anyhow::Result;
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::probe::take_scans;
use kerros::testkit::world::*;
use kerros::testkit::{Migrated, run_migration};
use kerros::{Add, Build, Change, Collision, Frozen, Migration, NoTx, Read, Remove, RkyvSpace};

use super::*;

#[test]
fn a_split_into_two_puts_every_row_in_the_one_target_it_belongs_to() -> Result<()> {
    let notes = notes_v2(30_000);
    take_scans();
    let migrated = run_migration::<SplitPinnedNotes>()?.seed::<NotesV2>("contacts/notes", notes.clone())?.run()?;
    assert_eq!(take_scans(), BTreeMap::from([("contacts/notes", notes.len() as u64)]), "one pass for both targets");
    let (pinned, loose): (Vec<_>, Vec<_>) = notes.into_iter().partition(|(_, note)| note.pinned);
    migrated.assert_rows::<NotesV2>("contacts/pinned", pinned)?;
    migrated.assert_rows::<NotesV2>("contacts/loose", loose)?;
    assert_eq!(migrated.spaces(), ["contacts/loose", "contacts/pinned"], "the source is removed");
    audited(&migrated)
}

/// Tags split by kind into a space per kind, each keyed by name alone. Kinds past the 17 are dropped.
#[derive(Migration)]
#[migration(group = contacts)]
pub struct SplitByKind {
    tags: Remove<TagsV2>,
    kind_00: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_01: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_02: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_03: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_04: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_05: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_06: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_07: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_08: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_09: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_10: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_11: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_12: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_13: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_14: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_15: Add<RkyvSpace<TagKeyV1, TagV2>>,
    kind_16: Add<RkyvSpace<TagKeyV1, TagV2>>,
}

fn of_kind(tags: &Frozen<TagsV2>, kind: u8) -> Build<'_, TagKeyV1, TagV2> {
    tags.filter_rekey(move |key, tag| {
        Ok((key.kind == kind).then_some((
            TagKeyV1 {
                name: key.name,
            },
            tag,
        )))
    })
    .on_collision(Collision::Fail)
}

impl Migration for SplitByKind {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let tags = &old.tags;
        Self::New {
            kind_00: of_kind(tags, 0),
            kind_01: of_kind(tags, 1),
            kind_02: of_kind(tags, 2),
            kind_03: of_kind(tags, 3),
            kind_04: of_kind(tags, 4),
            kind_05: of_kind(tags, 5),
            kind_06: of_kind(tags, 6),
            kind_07: of_kind(tags, 7),
            kind_08: of_kind(tags, 8),
            kind_09: of_kind(tags, 9),
            kind_10: of_kind(tags, 10),
            kind_11: of_kind(tags, 11),
            kind_12: of_kind(tags, 12),
            kind_13: of_kind(tags, 13),
            kind_14: of_kind(tags, 14),
            kind_15: of_kind(tags, 15),
            kind_16: of_kind(tags, 16),
        }
    }
}

/// Tags of 19 kinds, named so a name comes under several kinds
fn kinded_tags(count: u32) -> impl Iterator<Item = (TagKeyV2, TagV2)> {
    scattered(count).map(|n| {
        let key = TagKeyV2 {
            kind: (n % 19) as u8,
            name: format!("tag {}", n / 3),
        };
        (
            key,
            TagV2 {
                label: format!("Tag {n}"),
                color: n.wrapping_mul(2_654_435_761),
            },
        )
    })
}

fn check_split_by_kind(count: u32) -> Result<()> {
    take_scans();
    let migrated = run_migration::<SplitByKind>()?.seed::<TagsV2>("contacts/tags", kinded_tags(count))?.run()?;
    assert_eq!(take_scans(), BTreeMap::from([("contacts/tags", u64::from(count))]), "17 targets read their source once");
    let mut expected: BTreeMap<u8, Vec<(TagKeyV1, TagV2)>> = BTreeMap::new();
    for (key, tag) in kinded_tags(count) {
        if key.kind < 17 {
            expected.entry(key.kind).or_default().push((
                TagKeyV1 {
                    name: key.name,
                },
                tag,
            ));
        }
    }
    let mut spaces = Vec::new();
    for kind in 0..17u8 {
        let space = format!("contacts/kind_{kind:02}");
        migrated.assert_rows::<RkyvSpace<TagKeyV1, TagV2>>(&space, expected.remove(&kind).unwrap_or_default())?;
        spaces.push(space);
    }
    assert_eq!(migrated.spaces(), spaces, "the source is removed, and every target is there");
    audited(&migrated)
}

#[test]
fn a_split_into_seventeen_reads_its_source_once_and_puts_each_row_where_it_belongs() -> Result<()> {
    check_split_by_kind(100_000)
}

#[test]
#[ignore = "stress"]
fn stress_a_split_into_seventeen_of_a_million_rows() -> Result<()> {
    check_split_by_kind(1_000_000)
}

/// A key `Collision::Merge` settled, with the label there and the one arriving
type Combined = (String, String, String);

thread_local! {
    /// Every row `Collision::Merge` combined on this thread: the key, the row there and the one arriving
    static COMBINED: RefCell<Vec<Combined>> = const { RefCell::new(Vec::new()) };
}

/// A merge of the contacts' tags with the contacts' labels and the organizations' labels, in that order, whose keys can
/// collide, settled by `$rule`
macro_rules! merge {
    ($(#[doc = $doc:literal])* $name:ident, $rule:expr) => {
        $(#[doc = $doc])*
        #[derive(Migration)]
        #[migration(group = contacts)]
        pub struct $name {
            tags: Change<Tags, Tags>,
            labels: Remove<Tags>,
            #[migration(space = "orgs/labels")]
            org_labels: Remove<Tags>,
        }

        impl Migration for $name {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    tags: old.tags.copy().chain(old.labels.copy()).chain(old.org_labels.copy()).on_collision($rule),
                }
            }
        }
    };
}

merge!(MergeOrFail, Collision::Fail);
merge!(KeepFirst, Collision::Merge(Box::new(|_, first, _| Ok(first))));
merge!(KeepLast, Collision::Merge(Box::new(|_, _, last| Ok(last))));
merge!(
    /// Both labels kept, the one there first, with every merge logged
    Combine,
    Collision::Merge(Box::new(|key: &TagKeyV1, there: TagV1, arriving: TagV1| {
        COMBINED.with_borrow_mut(|combined| combined.push((key.name.clone(), there.label.clone(), arriving.label.clone())));
        Ok(TagV1 {
            label: format!("{}+{}", there.label, arriving.label),
        })
    }))
);

const MERGED: u32 = 60_000;

fn tag(n: u32, from: &str) -> (TagKeyV1, TagV1) {
    (
        TagKeyV1 {
            name: format!("{n:06}"),
        },
        TagV1 {
            label: format!("{from} {n}"),
        },
    )
}

/// The tags of the three sources: every `n` that `keeps` takes, each seeded in a scattered order
fn merge_sources(keeps: [fn(u32) -> bool; 3]) -> [Vec<(TagKeyV1, TagV1)>; 3] {
    let source = |keep: fn(u32) -> bool, from: &str| scattered(MERGED).filter(|n| keep(*n)).map(|n| tag(n, from)).collect();
    [source(keeps[0], "tags"), source(keeps[1], "labels"), source(keeps[2], "orgs")]
}

fn run_merge<M: Migration>(sources: &[Vec<(TagKeyV1, TagV1)>; 3]) -> Result<Migrated> {
    run_migration::<M>()?
        .seed::<Tags>("contacts/tags", sources[0].clone())?
        .seed::<Tags>("contacts/labels", sources[1].clone())?
        .seed::<Tags>("orgs/labels", sources[2].clone())?
        .run()
}

/// What a merge of `sources` in chain order makes, each source's rows in key order, settling a key that comes twice
/// with `settle`, and every collision it settles, in order
fn merged(
    sources: &[Vec<(TagKeyV1, TagV1)>; 3],
    settle: impl Fn(&TagV1, &TagV1) -> TagV1,
) -> (BTreeMap<TagKeyV1, TagV1>, Vec<Combined>) {
    let mut rows = BTreeMap::new();
    let mut collisions = Vec::new();
    for source in sources {
        let mut ordered = source.clone();
        ordered.sort();
        for (key, tag) in ordered {
            match rows.get(&key) {
                Some(there) => {
                    collisions.push((key.name.clone(), TagV1::clone(there).label, tag.label.clone()));
                    let settled = settle(there, &tag);
                    rows.insert(key, settled);
                }
                None => {
                    rows.insert(key, tag);
                }
            }
        }
    }
    (rows, collisions)
}

const OVERLAPPING: [fn(u32) -> bool; 3] = [|n| n % 2 == 0, |n| n % 3 == 0, |n| n % 5 == 0];

#[test]
fn a_merge_under_fail_takes_every_row_of_sources_that_never_collide() -> Result<()> {
    let sources = merge_sources([|n| n % 3 == 0, |n| n % 3 == 1, |n| n % 3 == 2]);
    let migrated = run_merge::<MergeOrFail>(&sources)?;
    let (expected, collisions) = merged(&sources, |_, _| unreachable!("they never collide"));
    assert!(collisions.is_empty());
    migrated.assert_rows::<Tags>("contacts/tags", expected)?;
    assert_eq!(migrated.spaces(), ["contacts/tags"], "both sources are removed");
    audited(&migrated)
}

/// The error a merge under `Collision::Fail` fails with when the source `from` brings the key `n` a second time
fn collided(from: &str, n: u32) -> String {
    let key = format!("{}00", hex::encode(format!("{n:06}")));
    format!(
        "migration `MergeOrFail`, building `contacts/tags` from `{from}`, at the key {key}: `contacts/tags` already has the \
         key {key}, and its rule is `Collision::Fail`"
    )
}

#[test]
fn a_merge_under_fail_fails_at_the_first_key_that_comes_twice_naming_the_source_of_the_second() -> Result<()> {
    let sources = merge_sources(OVERLAPPING);
    let failed = run_migration::<MergeOrFail>()?
        .seed::<Tags>("contacts/tags", sources[0].clone())?
        .seed::<Tags>("contacts/labels", sources[1].clone())?
        .seed::<Tags>("orgs/labels", sources[2].clone())?
        .failure()?;
    assert_eq!(failed.error, collided("contacts/labels", 0));
    assert_thrown_away(&failed)?;

    let sources = merge_sources([|n| n % 2 == 0, |n| n % 2 == 1, |n| n % 7 == 0 && n % 2 == 1]);
    let failed = run_migration::<MergeOrFail>()?
        .seed::<Tags>("contacts/tags", sources[0].clone())?
        .seed::<Tags>("contacts/labels", sources[1].clone())?
        .seed::<Tags>("orgs/labels", sources[2].clone())?
        .failure()?;
    assert_eq!(failed.error, collided("orgs/labels", 7), "only the second and third sources share keys");
    assert_thrown_away(&failed)
}

#[test]
fn a_merge_keeping_the_first_keeps_the_row_from_the_earliest_source() -> Result<()> {
    let sources = merge_sources(OVERLAPPING);
    let migrated = run_merge::<KeepFirst>(&sources)?;
    migrated.assert_rows::<Tags>("contacts/tags", merged(&sources, |there, _| there.clone()).0)?;
    audited(&migrated)
}

#[test]
fn a_merge_keeping_the_last_keeps_the_row_from_the_latest_source() -> Result<()> {
    let sources = merge_sources(OVERLAPPING);
    let migrated = run_merge::<KeepLast>(&sources)?;
    migrated.assert_rows::<Tags>("contacts/tags", merged(&sources, |_, arriving| arriving.clone()).0)?;
    audited(&migrated)
}

#[test]
fn a_merge_sees_its_sources_in_chain_order_and_their_rows_in_key_order_on_every_run() -> Result<()> {
    let sources = merge_sources(OVERLAPPING);
    let combine = |there: &TagV1, arriving: &TagV1| TagV1 {
        label: format!("{}+{}", there.label, arriving.label),
    };
    let (expected, collisions) = merged(&sources, combine);
    assert!(expected.values().any(|tag| tag.label.matches('+').count() == 2), "some keys come from all three");

    let mut runs = Vec::new();
    for run in 0..2 {
        COMBINED.take();
        let migrated = run_merge::<Combine>(&sources)?;
        migrated.assert_rows::<Tags>("contacts/tags", expected.clone())?;
        audited(&migrated)?;
        let seen = COMBINED.take();
        assert!(seen == collisions, "run {run}: the merges came in another order than the chain's and the keys'");
        runs.push(seen);
    }
    assert_eq!(runs[0].len(), collisions.len());
    Ok(())
}

/// Each user's pinned contacts moved out into a space of their own, keyed by user then contact, with where in the user's
/// list each was. A contact pinned twice keeps its first place.
#[derive(Migration)]
#[migration(group = users)]
pub struct MovePinsOut {
    users: Change<UsersV2, Users>,
    #[migration(space = "contacts/pins")]
    pins: Add<Pins>,
}

impl Migration for MovePinsOut {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old.users.map(|_, user| {
                Ok(UserV1 {
                    name: user.name,
                })
            }),
            pins: old
                .users
                .flat_map(|key, user| {
                    let pins = user.pinned.into_iter().enumerate();
                    Ok(pins.map(move |(at, contact)| {
                        (
                            PinKeyV1 {
                                user: key.id,
                                contact,
                            },
                            at as u32,
                        )
                    }))
                })
                .on_collision(Collision::Merge(Box::new(|_, first, _| Ok(first)))),
        }
    }
}

/// The user `id`, who pinned `id % 9` contacts, the last of them pinned twice when there are more than 4
fn user_v2(id: u32) -> (UserKeyV1, UserV2) {
    let mut pinned: Vec<u32> = (0..id % 9).map(|at| (id * 31 + at * 7_919) % 50_000).collect();
    if pinned.len() > 4 {
        pinned.push(pinned[0]);
    }
    (
        UserKeyV1 {
            id,
        },
        UserV2 {
            name: format!("User {id}"),
            pinned,
        },
    )
}

#[test]
fn normalizing_moves_embedded_rows_out_with_flat_map() -> Result<()> {
    const USERS: u32 = 30_000;
    take_scans();
    let migrated = run_migration::<MovePinsOut>()?.seed::<UsersV2>("users/users", scattered(USERS).map(user_v2))?.run()?;
    assert_eq!(take_scans(), BTreeMap::from([("users/users", u64::from(USERS))]), "both targets share one pass");

    let mut pins = BTreeMap::new();
    for id in 0..USERS {
        for (at, contact) in user_v2(id).1.pinned.into_iter().enumerate() {
            pins.entry(PinKeyV1 {
                user: id,
                contact,
            })
            .or_insert(at as u32);
        }
    }
    assert!(pins.len() > USERS as usize * 3, "most users pinned several");
    migrated.assert_rows::<Pins>("contacts/pins", pins)?;
    migrated.assert_rows::<Users>(
        "users/users",
        (0..USERS).map(|id| {
            (
                UserKeyV1 {
                    id,
                },
                UserV1 {
                    name: format!("User {id}"),
                },
            )
        }),
    )?;
    audited(&migrated)
}

/// Organizations looked up by name, the one with the lowest id for a name several have
#[derive(Migration)]
#[migration(group = orgs)]
pub struct IndexOrgNames {
    orgs: Read<OrgsV2>,
    by_name: Add<OrgNames>,
}

impl Migration for IndexOrgNames {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            by_name: old
                .orgs
                .rekey(|key, org| Ok((org.name, key)))
                .on_collision(Collision::Merge(Box::new(|_, first, _| Ok(first)))),
        }
    }
}

#[test]
fn denormalizing_backfills_a_lookup_space_with_rekey() -> Result<()> {
    const ORGS: u16 = 20_000;
    let orgs: Vec<_> = (0..ORGS).rev().map(org_v2).collect();
    let migrated = run_migration::<IndexOrgNames>()?.seed::<OrgsV2>("orgs/orgs", orgs.clone())?.run()?;
    let mut by_name = BTreeMap::new();
    for id in 0..ORGS {
        by_name.entry(format!("Org {}", id % 1_500)).or_insert(OrgKeyV1 {
            id,
        });
    }
    assert_eq!(by_name.len(), 1_500);
    migrated.assert_rows::<OrgNames>("orgs/by_name", by_name)?;
    migrated.assert_rows::<OrgsV2>("orgs/orgs", orgs)?;
    audited(&migrated)
}

/// A contact's key: its email, folded to lower case, or its id for one without
fn email_key(key: &ContactKeyV1, contact: &ContactV2) -> String {
    contact.email.as_deref().map_or_else(|| format!("~{:08}", key.id), str::to_lowercase)
}

/// Contacts keyed by email, failing on two with the same
#[derive(Migration)]
#[migration(group = contacts)]
pub struct KeyByEmail {
    contacts: Change<ContactsV2, RkyvSpace<String, ContactV2>>,
}

impl Migration for KeyByEmail {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.rekey(|key, contact| Ok((email_key(&key, &contact), contact))).on_collision(Collision::Fail),
        }
    }
}

/// Contacts keyed by email, two with the same merged into the first, which takes the other's name too
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DedupeByEmail {
    contacts: Change<ContactsV2, RkyvSpace<String, ContactV2>>,
}

impl Migration for DedupeByEmail {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.rekey(|key, contact| Ok((email_key(&key, &contact), contact))).on_collision(Collision::Merge(
                Box::new(|_, first: ContactV2, second: ContactV2| {
                    Ok(ContactV2 {
                        name: format!("{} & {}", first.name, second.name),
                        email: first.email,
                    })
                }),
            )),
        }
    }
}

#[test]
fn a_rekey_with_no_collisions_moves_every_row_to_its_new_key() -> Result<()> {
    const COUNT: u32 = 40_000;
    let contacts = || (0..COUNT).map(|id| contact_v2(id, COUNT * 2));
    let migrated = run_migration::<KeyByEmail>()?.seed::<ContactsV2>("contacts/contacts", contacts())?.run()?;
    let expected = contacts().map(|(key, contact)| {
        let email = match &contact.email {
            Some(email) => email.to_ascii_lowercase(),
            None => format!("~{:08}", key.id),
        };
        (email, contact)
    });
    migrated.assert_rows::<RkyvSpace<String, ContactV2>>("contacts/contacts", expected)?;
    audited(&migrated)
}

#[test]
fn a_rekey_that_collides_under_fail_names_the_row_that_came_second_and_the_key() -> Result<()> {
    const COUNT: u32 = 40_000;
    let failed = run_migration::<KeyByEmail>()?
        .seed::<ContactsV2>("contacts/contacts", scattered(COUNT).map(|id| contact_v2(id, COUNT)))?
        .failure()?;
    let mut seen = std::collections::BTreeSet::new();
    let (second, email) = (0..COUNT)
        .find_map(|id| {
            let email = contact_v2(id, COUNT).1.email?.to_ascii_lowercase();
            (!seen.insert(email.clone())).then_some((id, email))
        })
        .expect("some emails come twice");
    assert_eq!(
        failed.error,
        format!(
            "migration `KeyByEmail`, building `contacts/contacts` from `contacts/contacts`, at the key {second:08x}: \
             `contacts/contacts` already has the key {}, and its rule is `Collision::Fail`",
            hex::encode(email)
        )
    );
    assert_thrown_away(&failed)
}

/// What `DedupeByEmail` makes of `contacts`, in key order
fn deduped(contacts: impl Iterator<Item = (ContactKeyV1, ContactV2)>) -> BTreeMap<String, ContactV2> {
    let mut ordered: Vec<_> = contacts.collect();
    ordered.sort_by_key(|(key, _)| key.id);
    let mut rows = BTreeMap::<String, ContactV2>::new();
    for (key, contact) in ordered {
        let email = contact.email.as_ref().map_or_else(|| format!("~{:08}", key.id), |email| email.to_ascii_lowercase());
        match rows.get_mut(&email) {
            Some(first) => first.name = format!("{} & {}", first.name, contact.name),
            None => {
                rows.insert(email, contact);
            }
        }
    }
    rows
}

fn check_dedupe(count: u32) -> Result<()> {
    let migrated = run_migration::<DedupeByEmail>()?
        .seed::<ContactsV2>("contacts/contacts", scattered(count).map(|id| contact_v2(id, count)))?
        .run()?;
    let expected = deduped((0..count).map(|id| contact_v2(id, count)));
    assert!(expected.values().any(|contact| contact.name.contains('&')), "some were merged");
    migrated.assert_rows::<RkyvSpace<String, ContactV2>>("contacts/contacts", expected)?;
    audited(&migrated)
}

#[test]
fn a_dedupe_merges_every_row_that_shares_a_new_key() -> Result<()> {
    check_dedupe(100_000)
}

#[test]
#[ignore = "stress"]
fn stress_a_dedupe_of_a_million_rows() -> Result<()> {
    check_dedupe(1_000_000)
}

/// About 3 KB a contact, so 25,000 of them pass the 64 MiB a batch takes before it's committed, and a key's second row
/// half the space later lands in another batch than its first
#[test]
fn a_dedupe_settles_rows_whose_first_landed_in_an_earlier_batch() -> Result<()> {
    const COUNT: u32 = 25_000;
    let padded = |id: u32| {
        let (key, mut contact) = contact_v2(id, COUNT);
        contact.name = format!("{} {}", contact.name, "x".repeat(3_000 + (id % 97) as usize));
        (key, contact)
    };
    let migrated = run_migration::<DedupeByEmail>()?
        .seed::<ContactsV2>("contacts/contacts", scattered(COUNT).map(padded))?
        .run()?;
    let expected = deduped((0..COUNT).map(padded));
    assert!(expected.values().filter(|contact| contact.name.contains('&')).count() > 4_000);
    migrated.assert_rows::<RkyvSpace<String, ContactV2>>("contacts/contacts", expected)?;
    audited(&migrated)
}

/// Notes keyed by their contact's organization, the contact, and when
type GroupedNotes = RkyvSpace<(u16, u64, u64), NoteV2>;

/// Where a contact lives once contacts are grouped by organization. Contacts and the notes that point at them both call
/// it, so their keys agree.
fn grouped(key: ContactKeyV2, contact: &ContactV3) -> ContactKeyV3 {
    ContactKeyV3 {
        org: contact.org.map_or(0, |org| org as u16 + 1),
        id: key.id,
    }
}

/// Contacts grouped by organization, and their notes keyed by the contact's new key, so they still point at it. Notes
/// of a contact that's gone are dropped.
#[derive(Migration)]
#[migration(group = contacts)]
pub struct GroupByOrg {
    contacts: Change<RkyvSpace<ContactKeyV2, ContactV3>, RkyvSpace<ContactKeyV3, ContactV3>>,
    notes: Change<RkyvSpace<NoteKeyV2, NoteV2>, GroupedNotes>,
}

impl Migration for GroupByOrg {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.rekey(|key, contact| Ok((grouped(key, &contact), contact))).on_collision(Collision::Fail),
            notes: old
                .notes
                .filter_rekey(|key, note| {
                    let contact_key = ContactKeyV2 {
                        id: key.contact,
                    };
                    let Some(contact) = old.contacts.get(&NoTx, &contact_key)? else {
                        return Ok(None);
                    };
                    let ContactKeyV3 {
                        org,
                        id,
                    } = grouped(contact_key, &contact.deserialize()?);
                    Ok(Some(((org, id, key.at), note)))
                })
                .on_collision(Collision::Fail),
        }
    }
}

#[test]
fn references_follow_a_rekey_through_the_same_function() -> Result<()> {
    const COUNT: u32 = 30_000;
    let contact = |id: u32| {
        let contact = ContactV3 {
            name: format!("Contact {id}"),
            email: None,
            org: (!id.is_multiple_of(10)).then_some(id % 300),
            notes: id % 7,
        };
        (
            ContactKeyV2 {
                id: u64::from(id),
            },
            contact,
        )
    };
    let notes: Vec<_> = notes_v2(COUNT)
        .into_iter()
        .map(|(key, note)| {
            (
                NoteKeyV2 {
                    contact: u64::from(key.contact),
                    at: key.at,
                },
                note,
            )
        })
        .collect();
    let migrated = run_migration::<GroupByOrg>()?
        .seed::<RkyvSpace<ContactKeyV2, ContactV3>>("contacts/contacts", scattered(COUNT).map(contact))?
        .seed::<RkyvSpace<NoteKeyV2, NoteV2>>("contacts/notes", notes.clone())?
        .run()?;

    let org_of = |id: u64| -> u16 {
        match id % 10 {
            0 => 0,
            _ => (id % 300) as u16 + 1,
        }
    };
    let contacts = (0..COUNT).map(contact).map(|(key, contact)| {
        (
            ContactKeyV3 {
                org: org_of(key.id),
                id: key.id,
            },
            contact,
        )
    });
    migrated.assert_rows::<RkyvSpace<ContactKeyV3, ContactV3>>("contacts/contacts", contacts)?;
    let expected = notes
        .into_iter()
        .filter(|(key, _)| key.contact < u64::from(COUNT))
        .map(|(key, note)| ((org_of(key.contact), key.contact, key.at), note));
    migrated.assert_rows::<GroupedNotes>("contacts/notes", expected)?;

    let contacts: std::collections::BTreeSet<(u16, u64)> = migrated
        .rows::<RkyvSpace<ContactKeyV3, ContactV3>>("contacts/contacts")?
        .into_iter()
        .map(|(key, _)| (key.org, key.id))
        .collect();
    let dangling = migrated
        .rows::<GroupedNotes>("contacts/notes")?
        .into_iter()
        .filter(|((org, id, _), _)| !contacts.contains(&(*org, *id)))
        .count();
    assert_eq!(dangling, 0, "every note points at a contact under its new key");
    audited(&migrated)
}
