//! A seeded model of a store that migrations of every shape run on one after another, as an app's releases would
//!
//! Each step writes random rows into a space of the test world (creating it, emptying it, or a space a later migration
//! adds, as a squatter), or runs a random migration from a library of every shape, or just reopens the store. Every
//! migration has a plain-Rust reference of what it makes of the model's rows, or of the error it fails with: a builder
//! failing on a row picked at random, a conversion failing, a collision under `Collision::Fail`, an old space stored as
//! another type, a squatter with rows. After every step the store has to hold exactly the model's spaces and rows, read
//! raw and through the engine's own reads, and pass the store audit. A failure names the step, the seed and the log.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use anyhow::{Context, Result, bail};
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::world::*;
use kerros::testkit::{Raw, Recorded, Rng, Timeline, env_or, mismatches, seed, typed_space};
use kerros::{
    AliasSpace, Change, Collision, Discard, Migration, MigrationDecl, MigrationSpaces, NoTx, OpKind, Placement, Read, Rename,
    RkyvSpace,
};

use super::fields::{CountWords, DropUnreachable};
use super::names::PinsIntoUsers;
use super::reshape::{IndexOrgNames, MovePinsOut};

thread_local! {
    /// The id whose row a builder that can fail fails on, picked at random for a migration
    static FAIL_ON: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Fails on the row of `id` when it's the one picked to fail
fn fail_on(id: u32) -> Result<()> {
    match FAIL_ON.get() == Some(id) {
        true => bail!("row {id} fails on purpose"),
        false => Ok(()),
    }
}

/// Whether the row of `id` is the one picked to fail, as the reference sees it
fn fails(id: u32) -> bool {
    FAIL_ON.get() == Some(id)
}

/// Contacts' emails dropped, failing on the picked contact
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropEmails {
    contacts: Change<RkyvSpace<ContactKeyV1, ContactV2>, RkyvSpace<ContactKeyV1, ContactV1>>,
}

impl Migration for DropEmails {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|key, contact| {
                fail_on(key.id)?;
                Ok(ContactV1 {
                    name: contact.name,
                })
            }),
        }
    }
}

/// Contacts enriched with their organization's region, from another group, and their notes counted by prefix, failing
/// on the picked contact
#[derive(Migration)]
#[migration(group = contacts)]
pub struct Enrich {
    notes: Read<RkyvSpace<NoteKeyV1, NoteV2>>,
    #[migration(space = "orgs/orgs")]
    orgs: Read<RkyvSpace<OrgKeyV1, OrgV2>>,
    contacts: Change<RkyvSpace<ContactKeyV1, ContactV2>, RkyvSpace<ContactKeyV1, ContactV3>>,
}

impl Migration for Enrich {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|key, contact| {
                fail_on(key.id)?;
                let org = old.orgs.get(
                    &NoTx,
                    OrgKeyV1 {
                        id: (key.id % 60) as u16,
                    },
                )?;
                let org = org.map(|org| org.deserialize()).transpose()?;
                let notes = u32::try_from(old.notes.iter_keys_prefixed(&NoTx, key.id).count())?;
                Ok(ContactV3 {
                    name: contact.name,
                    email: contact.email,
                    org: org.map(|org| u32::from(org.region)),
                    notes,
                })
            }),
        }
    }
}

/// Contacts' organization and note count dropped
#[derive(Migration)]
#[migration(group = contacts)]
pub struct Unenrich {
    contacts: Change<RkyvSpace<ContactKeyV1, ContactV3>, RkyvSpace<ContactKeyV1, ContactV2>>,
}

impl Migration for Unenrich {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|_, contact| {
                Ok(ContactV2 {
                    name: contact.name,
                    email: contact.email,
                })
            }),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DiscardContacts {
    contacts: Discard<RkyvSpace<ContactKeyV1, ContactV1>>,
}

/// Notes' word counts dropped, failing on the picked contact's first note
#[derive(Migration)]
#[migration(group = contacts)]
pub struct UncountWords {
    notes: Change<RkyvSpace<NoteKeyV1, NoteV3>, RkyvSpace<NoteKeyV1, NoteV2>>,
}

impl Migration for UncountWords {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            notes: old.notes.map(|key, note| {
                fail_on(key.contact)?;
                Ok(NoteV2 {
                    text: note.text,
                    pinned: note.pinned,
                })
            }),
        }
    }
}

/// The pinned and the loose notes merged back, failing on a note that's in both
#[derive(Migration)]
#[migration(group = contacts)]
pub struct JoinNotes {
    pinned: kerros::Remove<RkyvSpace<NoteKeyV1, NoteV2>>,
    loose: kerros::Remove<RkyvSpace<NoteKeyV1, NoteV2>>,
    notes: kerros::Add<RkyvSpace<NoteKeyV1, NoteV2>>,
}

impl Migration for JoinNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            notes: old.pinned.copy().chain(old.loose.copy()).on_collision(Collision::Fail),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct MoveNotes {
    #[migration(to = "people/notes")]
    notes: Rename<RkyvSpace<NoteKeyV1, NoteV2>>,
}

#[derive(Migration)]
pub struct NotesBack {
    #[migration(space = "people/notes", to = "contacts/notes")]
    notes: Rename<RkyvSpace<NoteKeyV1, NoteV2>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DiscardNotes {
    notes: Discard<RkyvSpace<NoteKeyV1, NoteV2>>,
}

#[derive(Migration)]
#[migration(group = orgs)]
pub struct RenameOrgs {
    #[migration(to = "companies")]
    orgs: Rename<RkyvSpace<OrgKeyV1, OrgV2>>,
}

#[derive(Migration)]
#[migration(group = orgs)]
pub struct OrgsBack {
    #[migration(to = "orgs")]
    companies: Rename<RkyvSpace<OrgKeyV1, OrgV2>>,
}

#[derive(Migration)]
#[migration(group = orgs)]
pub struct DropOrgIndex {
    by_name: Discard<AliasSpace<String, OrgKeyV1>>,
}

/// A tag's new key: its kind from its name's length, and its name in lower case, so two names that differ only in case
/// collide
fn tag_key(key: &TagKeyV1) -> TagKeyV2 {
    TagKeyV2 {
        kind: (key.name.chars().count() % 3) as u8,
        name: key.name.to_lowercase(),
    }
}

/// Tags rekeyed by kind and lower-case name, failing on two that collide
#[derive(Migration)]
#[migration(group = contacts)]
pub struct RekeyTags {
    tags: Change<RkyvSpace<TagKeyV1, TagV1>, RkyvSpace<TagKeyV2, TagV1>>,
}

impl Migration for RekeyTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.tags.rekey(|key, tag| Ok((tag_key(&key), tag))).on_collision(Collision::Fail),
        }
    }
}

/// Tags rekeyed as [`RekeyTags`] does, the labels of two that collide joined, the first's first
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DedupeTags {
    tags: Change<RkyvSpace<TagKeyV1, TagV1>, RkyvSpace<TagKeyV2, TagV1>>,
}

impl Migration for DedupeTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.tags.rekey(|key, tag| Ok((tag_key(&key), tag))).on_collision(Collision::Merge(Box::new(
                |_, first: TagV1, second: TagV1| {
                    Ok(TagV1 {
                        label: format!("{}|{}", first.label, second.label),
                    })
                },
            ))),
        }
    }
}

/// Tags keyed by name again, the kind written before it, which never collides
#[derive(Migration)]
#[migration(group = contacts)]
pub struct TagsBack {
    tags: Change<RkyvSpace<TagKeyV2, TagV1>, RkyvSpace<TagKeyV1, TagV1>>,
}

impl Migration for TagsBack {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old
                .tags
                .rekey(|key, tag| {
                    Ok((
                        TagKeyV1 {
                            name: format!("{}{}", key.kind, key.name),
                        },
                        tag,
                    ))
                })
                .on_collision(Collision::Fail),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DiscardTags {
    tags: Discard<RkyvSpace<TagKeyV1, TagV1>>,
}

/// Turns a stored value as the engine reads it into the owned one the model holds
macro_rules! read_back {
    (rkyv, $value:expr) => {
        $value.deserialize()
    };
    (alias, $value:expr) => {
        Ok::<_, anyhow::Error>($value.get())
    };
}

/// Every type a space of the model can hold, with how a random key and value of it are made
macro_rules! kinds {
    ($($kind:ident($space:ty, $key:ty, $value:ty, $type_name:literal, $read:ident, $random_key:path, $random_value:path),)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Kind {
            $($kind,)*
        }

        /// A space's rows, as the model has them
        #[derive(Clone, Debug, PartialEq)]
        enum Rows {
            $($kind(BTreeMap<$key, $value>),)*
        }

        /// The rows of one kind, which the model hands out typed
        trait Held: Default + Clone {
            fn wrap(self) -> Rows;

            fn of(rows: &Rows) -> Option<&Self>;
        }

        $(impl Held for BTreeMap<$key, $value> {
            fn wrap(self) -> Rows {
                Rows::$kind(self)
            }

            fn of(rows: &Rows) -> Option<&Self> {
                match rows {
                    Rows::$kind(rows) => Some(rows),
                    #[allow(unreachable_patterns)]
                    _ => None,
                }
            }
        })*

        impl Kind {
            fn hash(self) -> u128 {
                match self {
                    $(Self::$kind => <$space as kerros::SpaceType>::HASH,)*
                }
            }

            /// The type the store records it as
            fn type_name(self) -> &'static str {
                match self {
                    $(Self::$kind => $type_name,)*
                }
            }

            /// Writes random rows into `name` as this kind, or empties it, removes a few, through the store and the
            /// model alike
            fn write(self, timeline: &Timeline, name: &'static str, model: &mut Model, rng: &mut Rng) -> Result<()> {
                match self {
                    $(Self::$kind => {
                        let mut rows: BTreeMap<$key, $value> = model.get(name);
                        let (written, removed): (Vec<($key, $value)>, Vec<$key>) = match rng.chance(10, "empty it") {
                            true => (Vec::new(), rows.keys().cloned().collect()),
                            false => {
                                let count = rng.range(0..40, "rows written");
                                let written = (0..count).map(|_| ($random_key(rng), $random_value(rng))).collect();
                                let existing: Vec<&$key> = rows.keys().collect();
                                let removed = match existing.is_empty() {
                                    true => Vec::new(),
                                    false => (0..rng.range(0..6, "rows removed"))
                                        .map(|_| existing[rng.below(existing.len(), "a row removed")].clone())
                                        .collect(),
                                };
                                (written, removed)
                            }
                        };
                        rows.extend(written.iter().cloned());
                        for key in &removed {
                            rows.remove(key);
                        }
                        timeline.write::<$space>(name, written, removed)?;
                        model.put(name, rows);
                    })*
                }
                Ok(())
            }
        }

        impl Rows {
            fn kind(&self) -> Kind {
                match self {
                    $(Self::$kind(_) => Kind::$kind,)*
                }
            }

            fn len(&self) -> usize {
                match self {
                    $(Self::$kind(rows) => rows.len(),)*
                }
            }

            /// Every way the store's rows of `name`, read raw, differ from these
            fn compare(&self, raw: &Raw, name: &str) -> Vec<String> {
                match self {
                    $(Self::$kind(rows) => match raw.typed_rows::<$space>(name) {
                        Ok(stored) => mismatches(stored, rows.clone()).into_iter().map(|problem| format!("`{name}`: {problem}")).collect(),
                        Err(error) => vec![format!("`{name}`: {error:#}")],
                    },)*
                }
            }

            /// Every way random reads of `name` through the engine's own reads differ from these: its length, and keys
            /// it holds and random ones
            fn reads(&self, spaces: &Recorded, name: &str, rng: &mut Rng) -> Result<Vec<String>> {
                let mut problems = Vec::new();
                match self {
                    $(Self::$kind(rows) => {
                        let space: $space = typed_space(spaces, name).with_context(|| format!("The store has no `{name}`"))?;
                        let length = space.len(&NoTx)?;
                        if length != rows.len() {
                            problems.push(format!("`{name}` reads as {length} rows, not {}", rows.len()));
                        }
                        let existing: Vec<&$key> = rows.keys().collect();
                        let mut keys: Vec<$key> = (0..2).map(|_| $random_key(rng)).collect();
                        if !existing.is_empty() {
                            keys.extend((0..3).map(|_| existing[rng.below(existing.len(), "a row read")].clone()));
                        }
                        for key in keys {
                            let read = space.get(&NoTx, &key)?.map(|value| read_back!($read, value)).transpose()?;
                            if read.as_ref() != rows.get(&key) {
                                problems.push(format!("`{name}`: {key:?} reads as {read:?}, not {:?}", rows.get(&key)));
                            }
                        }
                    })*
                }
                Ok(problems)
            }
        }
    };
}

kinds! {
    Contacts(RkyvSpace<ContactKeyV1, ContactV1>, ContactKeyV1, ContactV1, "RkyvSpace<ContactKeyV1, ContactV1>", rkyv, contact_key, contact_v1),
    ContactsV2(RkyvSpace<ContactKeyV1, ContactV2>, ContactKeyV1, ContactV2, "RkyvSpace<ContactKeyV1, ContactV2>", rkyv, contact_key, contact_v2),
    ContactsV3(RkyvSpace<ContactKeyV1, ContactV3>, ContactKeyV1, ContactV3, "RkyvSpace<ContactKeyV1, ContactV3>", rkyv, contact_key, contact_v3),
    Notes(RkyvSpace<NoteKeyV1, NoteV2>, NoteKeyV1, NoteV2, "RkyvSpace<NoteKeyV1, NoteV2>", rkyv, note_key, note_v2),
    NotesV3(RkyvSpace<NoteKeyV1, NoteV3>, NoteKeyV1, NoteV3, "RkyvSpace<NoteKeyV1, NoteV3>", rkyv, note_key, note_v3),
    Orgs(RkyvSpace<OrgKeyV1, OrgV2>, OrgKeyV1, OrgV2, "RkyvSpace<OrgKeyV1, OrgV2>", rkyv, org_key, org_v2),
    OrgNames(AliasSpace<String, OrgKeyV1>, String, OrgKeyV1, "AliasSpace<String, OrgKeyV1>", alias, org_name, org_key),
    Tags(RkyvSpace<TagKeyV1, TagV1>, TagKeyV1, TagV1, "RkyvSpace<TagKeyV1, TagV1>", rkyv, tag_key_v1, tag_v1),
    TagsV2(RkyvSpace<TagKeyV2, TagV1>, TagKeyV2, TagV1, "RkyvSpace<TagKeyV2, TagV1>", rkyv, tag_key_v2, tag_v1),
    Users(RkyvSpace<UserKeyV1, UserV1>, UserKeyV1, UserV1, "RkyvSpace<UserKeyV1, UserV1>", rkyv, user_key, user_v1),
    UsersV2(RkyvSpace<UserKeyV1, UserV2>, UserKeyV1, UserV2, "RkyvSpace<UserKeyV1, UserV2>", rkyv, user_key, user_v2),
    Pins(RkyvSpace<PinKeyV1, u32>, PinKeyV1, u32, "RkyvSpace<PinKeyV1, u32>", rkyv, pin_key, pin_at),
}

fn contact_key(rng: &mut Rng) -> ContactKeyV1 {
    ContactKeyV1 {
        id: rng.range(0..300, "contact") as u32,
    }
}

fn contact_v1(rng: &mut Rng) -> ContactV1 {
    ContactV1 {
        name: format!("Contact {}", rng.range(0..1_000, "name")),
    }
}

fn email(rng: &mut Rng) -> Option<String> {
    (!rng.chance(30, "no email")).then(|| format!("e{}@example.org", rng.range(0..1_000, "email")))
}

fn contact_v2(rng: &mut Rng) -> ContactV2 {
    ContactV2 {
        name: contact_v1(rng).name,
        email: email(rng),
    }
}

fn contact_v3(rng: &mut Rng) -> ContactV3 {
    let org = (!rng.chance(30, "no org")).then(|| rng.range(0..9, "org") as u32);
    ContactV3 {
        name: contact_v1(rng).name,
        email: email(rng),
        org,
        notes: rng.range(0..9, "notes") as u32,
    }
}

fn note_key(rng: &mut Rng) -> NoteKeyV1 {
    NoteKeyV1 {
        contact: rng.range(0..100, "note's contact") as u32,
        at: rng.range(0..4, "note's moment"),
    }
}

fn text(rng: &mut Rng) -> String {
    let words = rng.range(1..5, "words");
    (0..words).map(|word| format!("w{word}")).collect::<Vec<_>>().join(" ")
}

fn note_v2(rng: &mut Rng) -> NoteV2 {
    let text = match rng.chance(8, "an empty note") {
        true => String::new(),
        false => text(rng),
    };
    NoteV2 {
        text,
        pinned: rng.chance(50, "pinned"),
    }
}

fn note_v3(rng: &mut Rng) -> NoteV3 {
    let text = text(rng);
    NoteV3 {
        words: text.split(' ').count() as u32,
        text,
        pinned: rng.chance(50, "pinned"),
    }
}

fn org_key(rng: &mut Rng) -> OrgKeyV1 {
    OrgKeyV1 {
        id: rng.range(0..60, "org") as u16,
    }
}

fn org_name(rng: &mut Rng) -> String {
    format!("Org {}", rng.range(0..20, "org name"))
}

fn org_v2(rng: &mut Rng) -> OrgV2 {
    OrgV2 {
        name: org_name(rng),
        region: rng.range(0..9, "region") as u8,
    }
}

/// A name of up to three letters, each `a` or `b` in either case, so names that differ only in case come often
fn tag_name(rng: &mut Rng, letters: &[char]) -> String {
    let length = rng.range(1..4, "tag name's length");
    (0..length).map(|_| *rng.pick(letters, "letter")).collect()
}

fn tag_key_v1(rng: &mut Rng) -> TagKeyV1 {
    TagKeyV1 {
        name: tag_name(rng, &['a', 'A', 'b', 'B']),
    }
}

fn tag_key_v2(rng: &mut Rng) -> TagKeyV2 {
    TagKeyV2 {
        kind: rng.range(0..3, "kind") as u8,
        name: tag_name(rng, &['a', 'b']),
    }
}

fn tag_v1(rng: &mut Rng) -> TagV1 {
    TagV1 {
        label: format!("l{}", rng.range(0..100, "label")),
    }
}

fn user_key(rng: &mut Rng) -> UserKeyV1 {
    UserKeyV1 {
        id: rng.range(0..80, "user") as u32,
    }
}

fn user_v1(rng: &mut Rng) -> UserV1 {
    UserV1 {
        name: format!("User {}", rng.range(0..1_000, "user name")),
    }
}

fn user_v2(rng: &mut Rng) -> UserV2 {
    let pinned = (0..rng.range(0..6, "pins")).map(|_| rng.range(0..40, "pinned contact") as u32).collect();
    UserV2 {
        name: user_v1(rng).name,
        pinned,
    }
}

/// Users up to 100, past the 80 there are, so some pins are of users who are gone
fn pin_key(rng: &mut Rng) -> PinKeyV1 {
    PinKeyV1 {
        user: rng.range(0..100, "pin's user") as u32,
        contact: rng.range(0..40, "pin's contact") as u32,
    }
}

fn pin_at(rng: &mut Rng) -> u32 {
    rng.range(0..8, "pin's place") as u32
}

/// Every space the model writes, and the kinds it can be created as
const SPACES: &[(&str, &[Kind])] = &[
    ("contacts/contacts", &[Kind::Contacts, Kind::ContactsV2, Kind::ContactsV3]),
    ("contacts/notes", &[Kind::Notes, Kind::NotesV3]),
    ("contacts/pinned", &[Kind::Notes]),
    ("contacts/loose", &[Kind::Notes]),
    ("people/notes", &[Kind::Notes]),
    ("orgs/orgs", &[Kind::Orgs]),
    ("orgs/companies", &[Kind::Orgs]),
    ("orgs/by_name", &[Kind::OrgNames]),
    ("contacts/tags", &[Kind::Tags, Kind::TagsV2]),
    ("users/users", &[Kind::Users, Kind::UsersV2]),
    ("contacts/pins", &[Kind::Pins]),
];

/// Notes and pins live in trees of their own, and everything else in `shared`
fn placed(name: &str) -> Option<Placement> {
    match name {
        "contacts/notes" | "people/notes" | "contacts/pins" => Some(dedicated().into()),
        _ => None,
    }
}

/// What the store should hold: every space it has, by full name, with its rows. A space with no entry is absent.
#[derive(Clone, Debug, Default, PartialEq)]
struct Model {
    spaces: BTreeMap<&'static str, Rows>,
}

impl Model {
    /// The rows of `name`, none when it's absent
    fn get<T: Held>(&self, name: &str) -> T {
        self.spaces.get(name).and_then(T::of).cloned().unwrap_or_default()
    }

    fn put<T: Held>(&mut self, name: &'static str, rows: T) {
        self.spaces.insert(name, rows.wrap());
    }

    fn forget(&mut self, name: &str) {
        self.spaces.remove(name);
    }

    /// Moves `from`'s rows to `to`, as a rename does: `to` holds them, or is absent along with `from`
    fn rename(&mut self, from: &str, to: &'static str) {
        match self.spaces.remove(from) {
            Some(rows) => {
                self.spaces.insert(to, rows);
            }
            None => self.forget(to),
        }
    }
}

/// The error of a builder failing at the key `key` (in hex) of `source` while building `target`
fn failure(migration: &str, target: &str, source: &str, key: String, why: impl Display) -> String {
    format!("migration `{migration}`, building `{target}` from `{source}`, at the key {key}: {why}")
}

fn on_purpose(id: u32) -> String {
    format!("row {id} fails on purpose")
}

fn collision(migration: &str, target: &str, source: &str, key: String, new_key: String) -> String {
    failure(
        migration,
        target,
        source,
        key,
        format!("`{target}` already has the key {new_key}, and its rule is `Collision::Fail`"),
    )
}

fn contact_hex(key: &ContactKeyV1) -> String {
    format!("{:08x}", key.id)
}

fn note_hex(key: &NoteKeyV1) -> String {
    format!("{:08x}{:016x}", key.contact, key.at)
}

fn tag_v1_hex(key: &TagKeyV1) -> String {
    format!("{}00", hex::encode(&key.name))
}

fn tag_v2_hex(key: &TagKeyV2) -> String {
    format!("{:02x}{}00", key.kind, hex::encode(&key.name))
}

/// Refuses as the engine refuses a migration the store isn't ready for, checking each space it names in order: an old
/// space stored as another type, or a space with rows where it adds or renames one. A space the store doesn't have
/// reads as empty.
fn before_state(model: &Model, migration: &MigrationDecl) -> Result<(), String> {
    let squatter = |name: &str, does: String| match model.spaces.get(name) {
        Some(rows) if rows.len() > 0 => Err(format!(
            "migration `{}` {does}, but the store already has a `{name}` with rows, stored as `{}`. Merging the two isn't \
             something to guess at, so empty that space or discard it in a migration before this one.",
            migration.name,
            rows.kind().type_name()
        )),
        _ => Ok(()),
    };
    for op in migration.ops {
        let Some(old) = op.old_type else {
            squatter(op.space, format!("adds `{}`", op.space))?;
            continue;
        };
        if let Some(rows) = model.spaces.get(op.space)
            && rows.kind().hash() != old.hash
        {
            return Err(format!(
                "migration `{}`, field `{}`: its old type is `{}`, but the store has `{}` as `{}`",
                migration.name,
                op.field,
                old.type_text,
                op.space,
                rows.kind().type_name()
            ));
        }
        if let (OpKind::Rename, Some(to)) = (op.kind, op.to) {
            squatter(to, format!("renames `{}` to `{to}`", op.space))?;
        }
    }
    Ok(())
}

/// What a migration of the library makes of the model, once the store is ready for it, or the error it fails with
type Expect = fn(&Model) -> Result<Model, String>;

/// A migration of the library: its declaration, how it runs, and its reference
struct Shape {
    declaration: MigrationDecl,
    run: fn(&mut Timeline) -> Result<Result<(), String>>,
    expect: Expect,
}

impl Shape {
    fn of<M: Migration>(expect: Expect) -> Self {
        Self {
            declaration: <M as MigrationSpaces>::DECLARATION,
            run: Timeline::migrate::<M>,
            expect,
        }
    }

    fn name(&self) -> &'static str {
        self.declaration.name
    }

    /// What it makes of `model`, or the error it fails with
    fn outcome(&self, model: &Model) -> Result<Model, String> {
        before_state(model, &self.declaration)?;
        (self.expect)(model)
    }
}

fn library() -> Vec<Shape> {
    vec![
        Shape::of::<AddEmails>(|model| {
            let mut next = model.clone();
            let contacts: BTreeMap<ContactKeyV1, ContactV1> = model.get("contacts/contacts");
            let contacts: BTreeMap<_, _> = contacts
                .into_iter()
                .map(|(key, contact)| {
                    (
                        key,
                        ContactV2 {
                            name: contact.name,
                            email: None,
                        },
                    )
                })
                .collect();
            next.put("contacts/contacts", contacts);
            Ok(next)
        }),
        Shape::of::<DropEmails>(|model| {
            let mut next = model.clone();
            let contacts: BTreeMap<ContactKeyV1, ContactV2> = model.get("contacts/contacts");
            let mut built = BTreeMap::new();
            for (key, contact) in contacts {
                if fails(key.id) {
                    let target = "contacts/contacts";
                    return Err(failure("DropEmails", target, target, contact_hex(&key), on_purpose(key.id)));
                }
                built.insert(
                    key,
                    ContactV1 {
                        name: contact.name,
                    },
                );
            }
            next.put("contacts/contacts", built);
            Ok(next)
        }),
        Shape::of::<Enrich>(|model| {
            let mut next = model.clone();
            let contacts: BTreeMap<ContactKeyV1, ContactV2> = model.get("contacts/contacts");
            let orgs: BTreeMap<OrgKeyV1, OrgV2> = model.get("orgs/orgs");
            let notes: BTreeMap<NoteKeyV1, NoteV2> = model.get("contacts/notes");
            let mut built = BTreeMap::new();
            for (key, contact) in contacts {
                if fails(key.id) {
                    let target = "contacts/contacts";
                    return Err(failure("Enrich", target, target, contact_hex(&key), on_purpose(key.id)));
                }
                let org = orgs
                    .get(&OrgKeyV1 {
                        id: (key.id % 60) as u16,
                    })
                    .map(|org| u32::from(org.region));
                let count = notes.keys().filter(|note| note.contact == key.id).count() as u32;
                built.insert(
                    key,
                    ContactV3 {
                        name: contact.name,
                        email: contact.email,
                        org,
                        notes: count,
                    },
                );
            }
            next.put("contacts/contacts", built);
            Ok(next)
        }),
        Shape::of::<Unenrich>(|model| {
            let mut next = model.clone();
            let contacts: BTreeMap<ContactKeyV1, ContactV3> = model.get("contacts/contacts");
            let contacts: BTreeMap<_, _> = contacts
                .into_iter()
                .map(|(key, contact)| {
                    (
                        key,
                        ContactV2 {
                            name: contact.name,
                            email: contact.email,
                        },
                    )
                })
                .collect();
            next.put("contacts/contacts", contacts);
            Ok(next)
        }),
        Shape::of::<DropUnreachable>(|model| {
            let mut next = model.clone();
            let mut contacts: BTreeMap<ContactKeyV1, ContactV2> = model.get("contacts/contacts");
            contacts.retain(|_, contact| contact.email.is_some());
            next.put("contacts/contacts", contacts);
            Ok(next)
        }),
        Shape::of::<DiscardContacts>(|model| {
            let mut next = model.clone();
            next.forget("contacts/contacts");
            Ok(next)
        }),
        Shape::of::<CountWords>(|model| {
            let mut next = model.clone();
            let notes: BTreeMap<NoteKeyV1, NoteV2> = model.get("contacts/notes");
            let mut built = BTreeMap::new();
            for (key, note) in notes {
                if note.text.is_empty() {
                    let target = "contacts/notes";
                    return Err(failure("CountWords", target, target, note_hex(&key), "A note can't be empty"));
                }
                let words = note.text.split(' ').count() as u32;
                built.insert(
                    key,
                    NoteV3 {
                        text: note.text,
                        pinned: note.pinned,
                        words,
                    },
                );
            }
            next.put("contacts/notes", built);
            Ok(next)
        }),
        Shape::of::<UncountWords>(|model| {
            let mut next = model.clone();
            let notes: BTreeMap<NoteKeyV1, NoteV3> = model.get("contacts/notes");
            let mut built = BTreeMap::new();
            for (key, note) in notes {
                if fails(key.contact) {
                    let target = "contacts/notes";
                    return Err(failure("UncountWords", target, target, note_hex(&key), on_purpose(key.contact)));
                }
                built.insert(
                    key,
                    NoteV2 {
                        text: note.text,
                        pinned: note.pinned,
                    },
                );
            }
            next.put("contacts/notes", built);
            Ok(next)
        }),
        Shape::of::<SplitPinnedNotes>(|model| {
            let mut next = model.clone();
            let notes: BTreeMap<NoteKeyV1, NoteV2> = model.get("contacts/notes");
            let (pinned, loose): (BTreeMap<_, _>, BTreeMap<_, _>) = notes.into_iter().partition(|(_, note)| note.pinned);
            next.forget("contacts/notes");
            next.put("contacts/pinned", pinned);
            next.put("contacts/loose", loose);
            Ok(next)
        }),
        Shape::of::<JoinNotes>(|model| {
            let mut next = model.clone();
            let mut notes: BTreeMap<NoteKeyV1, NoteV2> = model.get("contacts/pinned");
            let loose: BTreeMap<NoteKeyV1, NoteV2> = model.get("contacts/loose");
            for (key, note) in loose {
                if notes.contains_key(&key) {
                    let hex = note_hex(&key);
                    return Err(collision("JoinNotes", "contacts/notes", "contacts/loose", hex.clone(), hex));
                }
                notes.insert(key, note);
            }
            next.forget("contacts/pinned");
            next.forget("contacts/loose");
            next.put("contacts/notes", notes);
            Ok(next)
        }),
        Shape::of::<MoveNotes>(|model| {
            let mut next = model.clone();
            next.rename("contacts/notes", "people/notes");
            Ok(next)
        }),
        Shape::of::<NotesBack>(|model| {
            let mut next = model.clone();
            next.rename("people/notes", "contacts/notes");
            Ok(next)
        }),
        Shape::of::<DiscardNotes>(|model| {
            let mut next = model.clone();
            next.forget("contacts/notes");
            Ok(next)
        }),
        Shape::of::<RenameOrgs>(|model| {
            let mut next = model.clone();
            next.rename("orgs/orgs", "orgs/companies");
            Ok(next)
        }),
        Shape::of::<OrgsBack>(|model| {
            let mut next = model.clone();
            next.rename("orgs/companies", "orgs/orgs");
            Ok(next)
        }),
        Shape::of::<IndexOrgNames>(|model| {
            let mut next = model.clone();
            let orgs: BTreeMap<OrgKeyV1, OrgV2> = model.get("orgs/orgs");
            let mut by_name = BTreeMap::new();
            for (key, org) in orgs {
                by_name.entry(org.name).or_insert(key);
            }
            next.put("orgs/by_name", by_name);
            Ok(next)
        }),
        Shape::of::<DropOrgIndex>(|model| {
            let mut next = model.clone();
            next.forget("orgs/by_name");
            Ok(next)
        }),
        Shape::of::<RekeyTags>(|model| {
            let mut next = model.clone();
            let tags: BTreeMap<TagKeyV1, TagV1> = model.get("contacts/tags");
            let mut built = BTreeMap::new();
            for (key, tag) in tags {
                let new_key = TagKeyV2 {
                    kind: (key.name.len() % 3) as u8,
                    name: key.name.to_ascii_lowercase(),
                };
                if built.contains_key(&new_key) {
                    let target = "contacts/tags";
                    return Err(collision("RekeyTags", target, target, tag_v1_hex(&key), tag_v2_hex(&new_key)));
                }
                built.insert(new_key, tag);
            }
            next.put("contacts/tags", built);
            Ok(next)
        }),
        Shape::of::<DedupeTags>(|model| {
            let mut next = model.clone();
            let tags: BTreeMap<TagKeyV1, TagV1> = model.get("contacts/tags");
            let mut built = BTreeMap::<TagKeyV2, TagV1>::new();
            for (key, tag) in tags {
                let new_key = TagKeyV2 {
                    kind: (key.name.len() % 3) as u8,
                    name: key.name.to_ascii_lowercase(),
                };
                match built.get_mut(&new_key) {
                    Some(first) => first.label = format!("{}|{}", first.label, tag.label),
                    None => {
                        built.insert(new_key, tag);
                    }
                }
            }
            next.put("contacts/tags", built);
            Ok(next)
        }),
        Shape::of::<TagsBack>(|model| {
            let mut next = model.clone();
            let tags: BTreeMap<TagKeyV2, TagV1> = model.get("contacts/tags");
            let tags: BTreeMap<_, _> = tags
                .into_iter()
                .map(|(key, tag)| {
                    (
                        TagKeyV1 {
                            name: format!("{}{}", key.kind, key.name),
                        },
                        tag,
                    )
                })
                .collect();
            next.put("contacts/tags", tags);
            Ok(next)
        }),
        Shape::of::<DiscardTags>(|model| {
            let mut next = model.clone();
            next.forget("contacts/tags");
            Ok(next)
        }),
        Shape::of::<MovePinsOut>(|model| {
            let mut next = model.clone();
            let users: BTreeMap<UserKeyV1, UserV2> = model.get("users/users");
            let mut pins = BTreeMap::new();
            for (key, user) in &users {
                for (at, contact) in user.pinned.iter().enumerate() {
                    pins.entry(PinKeyV1 {
                        user: key.id,
                        contact: *contact,
                    })
                    .or_insert(at as u32);
                }
            }
            let users: BTreeMap<_, _> = users
                .into_iter()
                .map(|(key, user)| {
                    (
                        key,
                        UserV1 {
                            name: user.name,
                        },
                    )
                })
                .collect();
            next.put("users/users", users);
            next.put("contacts/pins", pins);
            Ok(next)
        }),
        Shape::of::<PinsIntoUsers>(|model| {
            let mut next = model.clone();
            let users: BTreeMap<UserKeyV1, UserV1> = model.get("users/users");
            let pins: BTreeMap<PinKeyV1, u32> = model.get("contacts/pins");
            let users: BTreeMap<_, _> = users
                .into_iter()
                .map(|(key, user)| {
                    let mut pinned: Vec<(u32, u32)> =
                        pins.iter().filter(|(pin, _)| pin.user == key.id).map(|(pin, at)| (*at, pin.contact)).collect();
                    pinned.sort();
                    (
                        key,
                        UserV2 {
                            name: user.name,
                            pinned: pinned.into_iter().map(|(_, contact)| contact).collect(),
                        },
                    )
                })
                .collect();
            next.put("users/users", users);
            next.forget("contacts/pins");
            Ok(next)
        }),
    ]
}

/// What a run saw: for each migration, how often it ran and how each run ended, and how often each kind of failure came
#[derive(Debug, Default)]
struct Seen {
    /// How often each ran, succeeded, failed while building, and was refused before
    ran: BTreeMap<&'static str, [u32; 4]>,
    failures: BTreeMap<&'static str, u32>,
    writes: u32,
    emptied: u32,
    reopens: u32,
    migrations_run: usize,
}

impl Seen {
    fn add(&mut self, other: &Seen) {
        for (shape, counts) in &other.ran {
            let mine = self.ran.entry(shape).or_default();
            for (mine, theirs) in mine.iter_mut().zip(counts) {
                *mine += theirs;
            }
        }
        for (kind, count) in &other.failures {
            *self.failures.entry(kind).or_default() += count;
        }
        self.writes += other.writes;
        self.emptied += other.emptied;
        self.reopens += other.reopens;
        self.migrations_run += other.migrations_run;
    }
}

/// What kind of failure `error` is
fn failure_kind(error: &str) -> &'static str {
    match () {
        _ if error.contains("fails on purpose") => "a builder failing on a row",
        _ if error.contains("Collision::Fail") => "a collision under `Fail`",
        _ if error.contains("can't be empty") => "a failed conversion",
        _ if error.contains("its old type is") => "an old space stored as another type",
        _ if error.contains("with rows, stored as") => "a squatter with rows",
        _ => "something else",
    }
}

/// Every way the store differs from `model`: the spaces it has, each one's rows read raw, random reads through the
/// engine, and the store audit
fn check(timeline: &Timeline, model: &Model, committed: &[MigrationDecl], rng: &mut Rng) -> Result<Vec<String>> {
    let database = timeline.open()?;
    let raw = Raw::of(&database);
    let mut problems = Vec::new();
    let identity = committed.iter().fold(None, |before, migration| match before {
        None => Some(migration.hash),
        Some(before) => Some(kerros::__private::migrateable::fold_hashes(migration.hash, &[before])),
    });
    let last = raw.meta()?.last_migration.map(|last| (last.identity, last.name, last.count));
    let expected = identity.map(|identity| (identity, committed[committed.len() - 1].name.to_owned(), committed.len() as u64));
    if last != expected {
        problems.push(format!("the store's last migration is {last:?}, not {expected:?}"));
    }
    let stored: BTreeSet<&str> = database.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = model.spaces.keys().copied().collect();
    if stored != expected {
        problems.push(format!("the store has {stored:?}, not {expected:?}"));
    }
    for (name, rows) in &model.spaces {
        if stored.contains(name) {
            problems.extend(rows.compare(&raw, name));
            problems.extend(rows.reads(&database, name, rng)?);
        }
    }
    problems.extend(raw.audit()?.into_iter().map(|problem| format!("the audit: {problem}")));
    Ok(problems)
}

/// The id of a row to fail on: mostly a contact's that's there, which a builder that can fail is sure to reach, or any
fn failing_id(model: &Model, rng: &mut Rng) -> u32 {
    let contacts: BTreeMap<ContactKeyV1, ContactV2> = model.get("contacts/contacts");
    let notes: BTreeMap<NoteKeyV1, NoteV3> = model.get("contacts/notes");
    let there: Vec<u32> = contacts.keys().map(|key| key.id).chain(notes.keys().map(|key| key.contact)).collect();
    match there.is_empty() || rng.chance(25, "any id fails") {
        true => rng.range(0..300, "the id that fails") as u32,
        false => there[rng.below(there.len(), "the row there that fails")],
    }
}

/// Runs the model from `seed` for `steps` steps, favouring the migrations that succeeded least in it and in `before`
fn run(seed: u64, steps: usize, before: &Seen) -> Result<Seen> {
    let mut rng = Rng::new(seed);
    let mut timeline = Timeline::new(placed)?;
    let mut model = Model::default();
    let library = library();
    let mut seen = Seen::default();
    let mut committed = Vec::new();
    for step in 0..steps {
        let what = rng.range(0..100, "what happens");
        match what {
            0..40 => {
                let (name, kinds) = *rng.pick(SPACES, "space written");
                let kind = match model.spaces.get(name) {
                    Some(rows) => rows.kind(),
                    None => *rng.pick(kinds, "kind it's created as"),
                };
                rng.step(format!("{step}: the app writes `{name}` as {kind:?}"));
                kind.write(&timeline, name, &mut model, &mut rng)?;
                seen.writes += 1;
                if model.spaces[name].len() == 0 {
                    seen.emptied += 1;
                }
            }
            40..92 => {
                let ready: Vec<&Shape> =
                    library.iter().filter(|shape| before_state(&model, &shape.declaration).is_ok()).collect();
                let succeeded = |shape: &&Shape| {
                    let succeeded = |seen: &Seen| seen.ran.get(shape.name()).map_or(0, |counts| counts[1]);
                    succeeded(before) + succeeded(&seen)
                };
                let shape = match ready.is_empty() || rng.chance(15, "a migration the store may not be ready for") {
                    true => &library[rng.below(library.len(), "migration")],
                    false if rng.chance(50, "the ready one that succeeded least, in this run and the ones before") => {
                        ready.iter().copied().min_by_key(succeeded).expect("some migration is ready")
                    }
                    false => ready[rng.below(ready.len(), "migration the store is ready for")],
                };
                let failing = match rng.chance(35, "a row fails") {
                    true => Some(failing_id(&model, &mut rng)),
                    false => None,
                };
                FAIL_ON.set(failing);
                rng.step(format!("{step}: migration `{}`, failing on {failing:?}", shape.name()));
                let refused = before_state(&model, &shape.declaration).is_err();
                let expected = shape.outcome(&model);
                let outcome = (shape.run)(&mut timeline);
                FAIL_ON.set(None);
                let counts = seen.ran.entry(shape.name()).or_default();
                counts[0] += 1;
                match (outcome?, expected) {
                    (Ok(()), Ok(next)) => {
                        counts[1] += 1;
                        model = next;
                        committed.push(shape.declaration);
                    }
                    (Err(error), Err(expected)) if error == expected => {
                        counts[if refused {
                            3
                        } else {
                            2
                        }] += 1;
                        *seen.failures.entry(failure_kind(&error)).or_default() += 1;
                    }
                    (outcome, expected) => {
                        let expected = expected.map(|_| "it runs".to_owned());
                        bail!(rng.report(format!("migration `{}` ended as {outcome:?}, not as {expected:?}", shape.name())));
                    }
                }
            }
            _ => {
                rng.step(format!("{step}: the store is opened again"));
                seen.reopens += 1;
            }
        }
        let problems = check(&timeline, &model, &committed, &mut rng)?;
        if !problems.is_empty() {
            bail!(rng.report(problems.join("\n")));
        }
    }
    seen.migrations_run = timeline.ran();
    Ok(seen)
}

/// Runs the model from `runs` seeds, printing what each saw and what they saw together, and returns that
fn run_seeds(runs: u64, steps: usize) -> Result<Seen> {
    let mut total = Seen::default();
    for offset in 0..runs {
        let seed = seed().wrapping_add(offset);
        let seen = run(seed, steps, &total)?;
        println!(
            "seed {seed}: {} writes ({} leaving a space empty), {} reopens, {} migrations committed",
            seen.writes, seen.emptied, seen.reopens, seen.migrations_run
        );
        total.add(&seen);
    }
    println!("{:<20} {:>5} {:>9} {:>7} {:>7}", "migration", "ran", "succeeded", "failed", "refused");
    for (shape, [ran, succeeded, failed, refused]) in &total.ran {
        println!("{shape:<20} {ran:>5} {succeeded:>9} {failed:>7} {refused:>7}");
    }
    for (kind, count) in &total.failures {
        println!("{count:>5} failed as {kind}");
    }
    Ok(total)
}

#[test]
fn every_migration_of_every_shape_leaves_what_its_reference_says_or_fails_as_it_says() -> Result<()> {
    let seen = run_seeds(env_or("TESTKIT_MIGRATION_MODEL_RUNS", 3), env_or("TESTKIT_MIGRATION_MODEL_STEPS", 150))?;
    let never: Vec<&str> = library()
        .iter()
        .map(Shape::name)
        .filter(|name| seen.ran.get(name).is_none_or(|counts| counts[1] == 0))
        .collect();
    assert!(never.is_empty(), "these never ran to the end: {never:?}");
    for kind in [
        "a builder failing on a row",
        "a collision under `Fail`",
        "a failed conversion",
        "an old space stored as another type",
        "a squatter with rows",
    ] {
        assert!(seen.failures.contains_key(kind), "no migration failed as {kind}");
    }
    assert!(!seen.failures.contains_key("something else"));
    Ok(())
}

#[test]
#[ignore = "stress"]
fn stress_every_migration_of_every_shape_leaves_what_its_reference_says_or_fails_as_it_says() -> Result<()> {
    run_seeds(env_or("TESTKIT_MIGRATION_MODEL_RUNS", 40), env_or("TESTKIT_MIGRATION_MODEL_STEPS", 400)).map(drop)
}
