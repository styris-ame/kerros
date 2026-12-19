//! Crashes inside a migration, each a real abort in a child: every point for a split, a merge, a rename, a fold and dedicated targets
//!
//! After each crash the store has to be exactly at the migration before or exactly after it, and the next open has to
//! leave it byte for byte as an open with no crash did, which also means no id was handed out twice. The same holds
//! after crashing at one point twice in a row, after a builder that fails, and with the builder's code fixed between
//! attempts.

#![allow(dead_code, reason = "a schema a test only opens a store with is never read")]

mod failures;
mod points;
mod twice;

use anyhow::{Result, bail};
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::migrate::seed;
use kerros::testkit::recovery::Recovery;
use kerros::testkit::world::*;
use kerros::testkit::{CrashPoint, Raw, TempStore, assert_none, opening};
use kerros::{
    Add, Change, Collision, Database, Dedicated, Discard, Migration, MigrationSpaces, NoTx, Remove, Rename, RkyvSpace, Schema,
    SpaceGroup,
};

pub type Notes = RkyvSpace<NoteKeyV1, NoteV1>;
pub type NotesV2 = RkyvSpace<NoteKeyV1, NoteV2>;
pub type NotesV3 = RkyvSpace<NoteKeyV1, NoteV3>;
pub type Tags = RkyvSpace<TagKeyV1, TagV1>;
pub type Orgs = RkyvSpace<OrgKeyV1, OrgV1>;
pub type Users = RkyvSpace<UserKeyV1, UserV1>;
pub type UsersV2 = RkyvSpace<UserKeyV1, UserV2>;
pub type Pins = RkyvSpace<PinKeyV1, u32>;

/// The migration every store here ran before the one that crashes, so the one before is a real one
#[derive(Migration)]
#[migration(group = scratch)]
pub struct DropScratch {
    old: Discard<RkyvSpace<u32, u32>>,
}

/// Settings for a dedicated target unlike any tree's before it, so a target created with the wrong ones shows
pub fn journal() -> Dedicated {
    Dedicated::new(2 * 1024 * 1024)
}

/// The note `at` of `contact`, pinned every fifth
pub fn note(contact: u32, at: u64) -> (NoteKeyV1, NoteV2) {
    let key = NoteKeyV1 {
        contact,
        at,
    };
    let note = NoteV2 {
        text: format!("Note {at} of contact {contact}, {}", "words ".repeat((at % 7) as usize)),
        pinned: at.is_multiple_of(5),
    };
    (key, note)
}

/// `contacts` contacts with `each` notes apiece
pub fn notes(contacts: u32, each: u64) -> Vec<(NoteKeyV1, NoteV2)> {
    (0..contacts).flat_map(|contact| (0..each).map(move |at| note(contact, at))).collect()
}

/// A store created as `S`, with `write` writing its rows, closed
fn seeded<S: Schema>(write: impl FnOnce(&Database<S>) -> Result<()>) -> Result<TempStore> {
    let store = TempStore::new()?;
    store.with::<S, _>(write)?;
    Ok(store)
}

// A split into three targets, every row read once

#[derive(SpaceGroup)]
pub struct Inbox {
    pub notes: NotesV2,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch])]
pub struct SplitBefore {
    pub inbox: Inbox,
}

/// The notes split three ways by when they were written
#[derive(Migration)]
#[migration(group = inbox)]
pub struct SplitNotes {
    notes: Remove<NotesV2>,
    first: Add<NotesV2>,
    second: Add<NotesV2>,
    third: Add<NotesV2>,
}

impl Migration for SplitNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            first: old.notes.filter_map(|key, note| Ok((key.at % 3 == 0).then_some(note))),
            second: old.notes.filter_map(|key, note| Ok((key.at % 3 == 1).then_some(note))),
            third: old.notes.filter_map(|key, note| Ok((key.at % 3 == 2).then_some(note))),
        }
    }
}

/// [`SplitNotes`] as first written: it puts rows under keys no fixed build writes, with text no fixed build writes, and
/// fails on a contact near the end, past several batches
#[derive(Migration)]
#[migration(group = inbox)]
pub struct SplitNotesBroken {
    notes: Remove<NotesV2>,
    first: Add<NotesV2>,
    second: Add<NotesV2>,
    third: Add<NotesV2>,
}

/// The contact a broken builder fails on, past every batch but the last
pub const BROKEN_AT: u32 = 270;

/// What a broken builder makes of `key`: a key no fixed build writes, failing on [`BROKEN_AT`]
fn broken_key(contact: u32, at: u64) -> Result<NoteKeyV1> {
    if contact == BROKEN_AT {
        bail!("contact {contact} breaks the builder");
    }
    Ok(NoteKeyV1 {
        contact: contact + 1_000_000,
        at,
    })
}

impl Migration for SplitNotesBroken {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let wrong = |key: NoteKeyV1, mut note: NoteV2| {
            note.text = "broken".to_owned();
            Ok((broken_key(key.contact, key.at)?, note))
        };
        Self::New {
            first: old.notes.rekey(wrong).on_collision(Collision::Fail),
            second: old.notes.filter_map(|_, _| Ok(None)),
            third: old.notes.filter_map(|key, note| Ok((key.at % 3 == 2).then_some(note))),
        }
    }
}

#[derive(SpaceGroup)]
pub struct SplitInbox {
    pub first: NotesV2,
    pub second: NotesV2,
    pub third: NotesV2,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, SplitNotes])]
pub struct SplitAfter {
    pub inbox: SplitInbox,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, SplitNotesBroken])]
pub struct SplitAfterBroken {
    pub inbox: SplitInbox,
}

/// The notes a split runs on
pub fn split_notes() -> Vec<(NoteKeyV1, NoteV2)> {
    notes(300, 100)
}

pub fn split_store() -> Result<TempStore> {
    seeded::<SplitBefore>(|database| seed(database, &database.inbox.notes, split_notes()).map(drop))
}

pub fn split_reference(raw: &Raw) -> Result<()> {
    for (space, third) in [("inbox/first", 0), ("inbox/second", 1), ("inbox/third", 2)] {
        raw.assert_rows::<NotesV2>(space, split_notes().into_iter().filter(|(key, _)| key.at % 3 == third))?;
    }
    Ok(())
}

// A merge of two spaces whose keys collide, settled by `Collision::Merge`

#[derive(SpaceGroup)]
pub struct Tagging {
    pub tags: Tags,
    pub labels: Tags,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch])]
pub struct MergeBefore {
    pub tagging: Tagging,
}

/// The labels merged into the tags, a label on a tag's name joined to it
#[derive(Migration)]
#[migration(group = tagging)]
pub struct MergeTags {
    tags: Change<Tags, Tags>,
    labels: Remove<Tags>,
}

impl Migration for MergeTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let joined = |_: &TagKeyV1, there: TagV1, arriving: TagV1| {
            Ok(TagV1 {
                label: format!("{}+{}", there.label, arriving.label),
            })
        };
        Self::New {
            tags: old.tags.copy().chain(old.labels.copy()).on_collision(Collision::Merge(Box::new(joined))),
        }
    }
}

/// [`MergeTags`] as first written, refusing any collision, which the first label on a tag's name is
#[derive(Migration)]
#[migration(group = tagging)]
pub struct MergeTagsFailing {
    tags: Change<Tags, Tags>,
    labels: Remove<Tags>,
}

impl Migration for MergeTagsFailing {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.tags.copy().chain(old.labels.copy()).on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct Merged {
    pub tags: Tags,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, MergeTags])]
pub struct MergeAfter {
    pub tagging: Merged,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, MergeTagsFailing])]
pub struct MergeAfterFailing {
    pub tagging: Merged,
}

fn tag(id: u32, label: &str) -> (TagKeyV1, TagV1) {
    let key = TagKeyV1 {
        name: format!("tag {id:05}"),
    };
    (
        key,
        TagV1 {
            label: format!("{label} {id}"),
        },
    )
}

/// Rows of tags
pub type TagRows = Vec<(TagKeyV1, TagV1)>;

/// The tags, and the labels, a third of which are on a tag's name
pub fn tags_and_labels() -> (TagRows, TagRows) {
    ((0..15_000).map(|id| tag(id, "tag")).collect(), (10_000..25_000).map(|id| tag(id, "label")).collect())
}

pub fn merge_store() -> Result<TempStore> {
    let (tags, labels) = tags_and_labels();
    seeded::<MergeBefore>(|database| {
        seed(database, &database.tagging.tags, tags)?;
        seed(database, &database.tagging.labels, labels).map(drop)
    })
}

pub fn merge_reference(raw: &Raw) -> Result<()> {
    let (tags, labels) = tags_and_labels();
    let mut merged: std::collections::BTreeMap<TagKeyV1, TagV1> = tags.into_iter().collect();
    for (key, label) in labels {
        merged
            .entry(key)
            .and_modify(|there| there.label = format!("{}+{}", there.label, label.label))
            .or_insert(label);
    }
    raw.assert_rows::<Tags>("tagging/tags", merged)
}

// A rename whose new name the schema places in a tree of its own, which staging moves it into

#[derive(SpaceGroup)]
pub struct Companies {
    pub orgs: Orgs,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch])]
pub struct RenameBefore {
    pub companies: Companies,
}

#[derive(Migration)]
#[migration(group = companies)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<Orgs>,
}

#[derive(SpaceGroup)]
pub struct Organizations {
    #[space(options = dedicated())]
    pub organizations: Orgs,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, RenameOrgs])]
pub struct RenameAfter {
    pub companies: Organizations,
}

pub fn orgs() -> Vec<(OrgKeyV1, OrgV1)> {
    (0..20_000)
        .map(|id| {
            let key = OrgKeyV1 {
                id,
            };
            (
                key,
                OrgV1 {
                    name: format!("Organization {id}"),
                },
            )
        })
        .collect()
}

pub fn rename_store() -> Result<TempStore> {
    seeded::<RenameBefore>(|database| seed(database, &database.companies.orgs, orgs()).map(drop))
}

pub fn rename_reference(raw: &Raw) -> Result<()> {
    raw.assert_rows::<Orgs>("companies/organizations", orgs())
}

// A space folded into its users' rows with `.consuming`, from another group

#[derive(SpaceGroup)]
pub struct People {
    pub users: Users,
}

#[derive(SpaceGroup)]
pub struct Pinning {
    pub pins: Pins,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch])]
pub struct FoldBefore {
    pub people: People,
    pub pinning: Pinning,
}

/// Each user's pins, read by the user's prefix, folded into the user in the order they were pinned
#[derive(Migration)]
#[migration(group = people)]
pub struct FoldPins {
    users: Change<Users, UsersV2>,
    #[migration(space = "pinning/pins")]
    pins: Remove<Pins>,
}

/// The pins of the user `id`, in the order they were pinned
fn pinned(old: &kerros::Frozen<Pins>, id: u32) -> Result<Vec<u32>> {
    let mut pinned = Vec::new();
    for pin in old.iter_prefixed(&NoTx, id) {
        let (pin, at) = pin?;
        pinned.push((at.deserialize()?, pin.get().contact));
    }
    pinned.sort_unstable();
    Ok(pinned.into_iter().map(|(_, contact)| contact).collect())
}

impl Migration for FoldPins {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old
                .users
                .map(|key, user| {
                    Ok(UserV2 {
                        name: user.name,
                        pinned: pinned(&old.pins, key.id)?,
                    })
                })
                .consuming(&old.pins),
        }
    }
}

/// [`FoldPins`] as first written, which forgets every pin and fails on a user near the end
#[derive(Migration)]
#[migration(group = people)]
pub struct FoldPinsBroken {
    users: Change<Users, UsersV2>,
    #[migration(space = "pinning/pins")]
    pins: Remove<Pins>,
}

impl Migration for FoldPinsBroken {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old
                .users
                .map(|key, user| match key.id {
                    18_000 => bail!("user {} breaks the builder", key.id),
                    _ => Ok(UserV2 {
                        name: format!("{} (broken)", user.name),
                        pinned: Vec::new(),
                    }),
                })
                .consuming(&old.pins),
        }
    }
}

#[derive(SpaceGroup)]
pub struct Folded {
    pub users: UsersV2,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, FoldPins])]
pub struct FoldAfter {
    pub people: Folded,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, FoldPinsBroken])]
pub struct FoldAfterBroken {
    pub people: Folded,
}

const USERS: u32 = 20_000;

pub fn users() -> Vec<(UserKeyV1, UserV1)> {
    (0..USERS)
        .map(|id| {
            let key = UserKeyV1 {
                id,
            };
            (
                key,
                UserV1 {
                    name: format!("User {id}"),
                },
            )
        })
        .collect()
}

/// The user `id` pinned `id % 5` contacts, in reverse order of their keys, and the 100 users past the last are gone
/// with their pins left behind, which the fold never looks up
pub fn pins() -> Vec<(PinKeyV1, u32)> {
    (0..USERS + 100)
        .flat_map(|user| {
            let count = user % 5;
            (0..count).map(move |at| {
                let key = PinKeyV1 {
                    user,
                    contact: (user * 7 + at * 13) % 50_000,
                };
                (key, count - 1 - at)
            })
        })
        .collect()
}

pub fn fold_store() -> Result<TempStore> {
    seeded::<FoldBefore>(|database| {
        seed(database, &database.people.users, users())?;
        seed(database, &database.pinning.pins, pins()).map(drop)
    })
}

pub fn fold_reference(raw: &Raw) -> Result<()> {
    let pins = pins();
    let folded = users().into_iter().map(|(key, user)| {
        let mut pinned: Vec<(u32, u32)> =
            pins.iter().filter(|(pin, _)| pin.user == key.id).map(|(pin, at)| (*at, pin.contact)).collect();
        pinned.sort_unstable();
        (
            key,
            UserV2 {
                name: user.name,
                pinned: pinned.into_iter().map(|(_, contact)| contact).collect(),
            },
        )
    });
    raw.assert_rows::<UsersV2>("people/users", folded)
}

// Dedicated targets built from a dedicated source, the old tree dropped once the migration commits

#[derive(SpaceGroup)]
pub struct Journal {
    #[space(options = dedicated())]
    pub entries: Notes,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch])]
pub struct DedicatedBefore {
    pub journal: Journal,
}

/// The entries pinned every fifth, and the pinned ones copied into a tree of their own
#[derive(Migration)]
#[migration(group = journal)]
pub struct PinEntries {
    entries: Change<Notes, NotesV2>,
    pinned: Add<NotesV2>,
}

impl Migration for PinEntries {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let pin = |key: &NoteKeyV1, entry: NoteV1| NoteV2 {
            text: entry.text,
            pinned: key.at.is_multiple_of(5),
        };
        Self::New {
            entries: old.entries.map(move |key, entry| Ok(pin(&key, entry))),
            pinned: old.entries.filter_map(move |key, entry| Ok(key.at.is_multiple_of(5).then(|| pin(&key, entry)))),
        }
    }
}

/// [`PinEntries`] as first written, which pins every entry and fails on a contact near the end
#[derive(Migration)]
#[migration(group = journal)]
pub struct PinEntriesBroken {
    entries: Change<Notes, NotesV2>,
    pinned: Add<NotesV2>,
}

impl Migration for PinEntriesBroken {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        let pin = |key: NoteKeyV1, entry: NoteV1| {
            Ok((
                broken_key(key.contact, key.at)?,
                NoteV2 {
                    text: entry.text,
                    pinned: true,
                },
            ))
        };
        Self::New {
            entries: old.entries.map(|_, entry| {
                Ok(NoteV2 {
                    text: entry.text,
                    pinned: true,
                })
            }),
            pinned: old.entries.rekey(pin).on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct PinnedJournal {
    #[space(options = dedicated())]
    pub entries: NotesV2,
    #[space(options = journal())]
    pub pinned: NotesV2,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, PinEntries])]
pub struct DedicatedAfter {
    pub journal: PinnedJournal,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, PinEntriesBroken])]
pub struct DedicatedAfterBroken {
    pub journal: PinnedJournal,
}

/// The journal's entries, as written before they could be pinned
pub fn entries() -> Vec<(NoteKeyV1, NoteV1)> {
    notes(300, 100)
        .into_iter()
        .map(|(key, note)| {
            (
                key,
                NoteV1 {
                    text: note.text,
                },
            )
        })
        .collect()
}

pub fn dedicated_store() -> Result<TempStore> {
    seeded::<DedicatedBefore>(|database| seed(database, &database.journal.entries, entries()).map(drop))
}

pub fn dedicated_reference(raw: &Raw) -> Result<()> {
    pinned_entries(raw)?;
    let meta = raw.meta()?;
    for (space, settings) in [("journal/entries", dedicated()), ("journal/pinned", journal())] {
        let tree = &meta.spaces[space].tree;
        assert_eq!(meta.trees.get(tree), Some(&settings), "`{space}` lives in `{tree}`, created with its schema's settings");
    }
    Ok(())
}

/// Checks the journal's entries were pinned every fifth, and the pinned ones copied
fn pinned_entries(raw: &Raw) -> Result<()> {
    let pinned = |(key, entry): (NoteKeyV1, NoteV1)| {
        let pinned = key.at.is_multiple_of(5);
        (
            key,
            NoteV2 {
                text: entry.text,
                pinned,
            },
        )
    };
    raw.assert_rows::<NotesV2>("journal/entries", entries().into_iter().map(pinned))?;
    raw.assert_rows::<NotesV2>("journal/pinned", entries().into_iter().map(pinned).filter(|(_, note)| note.pinned))
}

// The same migration, its targets placed in `shared`, which a store holding only dedicated spaces doesn't have yet

#[derive(SpaceGroup)]
pub struct SharedJournal {
    pub entries: NotesV2,
    pub pinned: NotesV2,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, PinEntries])]
pub struct SharedAfter {
    pub journal: SharedJournal,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, PinEntriesBroken])]
pub struct SharedAfterBroken {
    pub journal: SharedJournal,
}

/// The dedicated journal, in a store that has no `shared` yet
pub fn shared_store() -> Result<TempStore> {
    let store = dedicated_store()?;
    anyhow::ensure!(!store.raw()?.exists("shared"), "a store of dedicated spaces alone has `shared` already");
    Ok(store)
}

pub fn shared_reference(raw: &Raw) -> Result<()> {
    pinned_entries(raw)?;
    let meta = raw.meta()?;
    for space in ["journal/entries", "journal/pinned"] {
        assert_eq!(meta.spaces[space].tree, "shared", "`{space}` moved into `shared`");
    }
    Ok(())
}

/// One shape of migration a store is crashed in: the store before it, the open that runs it, and its reference
pub struct Shape {
    pub name: &'static str,
    pub store: fn() -> Result<TempStore>,
    pub migrate: kerros::testkit::CrashBody,
    pub reference: fn(&Raw) -> Result<()>,
    /// The same migration's builder as first written, which fails, if it has one
    pub broken: Option<kerros::testkit::CrashBody>,
}

pub const SPLIT: Shape = Shape {
    name: "a split",
    store: split_store,
    migrate: opening::<SplitAfter>,
    reference: split_reference,
    broken: Some(opening::<SplitAfterBroken>),
};

pub const MERGE: Shape = Shape {
    name: "a merge",
    store: merge_store,
    migrate: opening::<MergeAfter>,
    reference: merge_reference,
    broken: Some(opening::<MergeAfterFailing>),
};

pub const RENAME: Shape = Shape {
    name: "a rename",
    store: rename_store,
    migrate: opening::<RenameAfter>,
    reference: rename_reference,
    broken: None,
};

pub const FOLD: Shape = Shape {
    name: "a fold",
    store: fold_store,
    migrate: opening::<FoldAfter>,
    reference: fold_reference,
    broken: Some(opening::<FoldAfterBroken>),
};

pub const DEDICATED: Shape = Shape {
    name: "dedicated targets",
    store: dedicated_store,
    migrate: opening::<DedicatedAfter>,
    reference: dedicated_reference,
    broken: Some(opening::<DedicatedAfterBroken>),
};

pub const FIRST_SHARED: Shape = Shape {
    name: "targets in a `shared` not made yet",
    store: shared_store,
    migrate: opening::<SharedAfter>,
    reference: shared_reference,
    broken: Some(opening::<SharedAfterBroken>),
};

impl Shape {
    /// The shape's store, and the same store opened with no crash, checked against the reference and the audit
    pub fn recovery(&self) -> Result<Recovery> {
        let recovery = Recovery::new((self.store)()?, self.migrate)?;
        let clean = recovery.clean().raw()?;
        (self.reference)(&clean)?;
        assert_none(&format!("the audit after {} with no crash", self.name), &clean.audit()?);
        Ok(recovery)
    }
}

/// Whether a crash at `point` comes after the migration's commit is synced, so the store has to be after it, or before
/// its commit, so the store has to be before it. A crash between the commit and its sync can leave either.
pub fn expected_side(point: CrashPoint) -> Option<kerros::testkit::recovery::Side> {
    use kerros::testkit::recovery::Side;
    match point {
        CrashPoint::MigrationCommitted => None,
        point if point < CrashPoint::MigrationCommitted => Some(Side::Before),
        _ => Some(Side::After),
    }
}
