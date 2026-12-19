//! Upgrades: six releases of one app opened in random order by a seeded model, with crashes, against a reference
//!
//! Each release is a schema of its own over the same two groups, listing two migrations more than the one before, the
//! ones released before it locked and the oldest pruned in the last two. The model writes rows at the release the store
//! was last opened with, now and then crashes an open in a child at a random point it reaches, and opens the store with
//! a random release: the same, the next, several ahead, an older one or one pruned past the store, which have to be
//! refused with their message and leave every file as it was. After every open every space is compared with a reference
//! worked out in plain Rust.

#![allow(dead_code, reason = "the locked copies of the newest migrations are only there to keep the chain whole")]

mod model;
mod releases;

use kerros::prelude::*;
use kerros::testkit::world::*;
use kerros::{Add, Change, Collision, Discard, Migration, MigrationDecl, MigrationSpaces, NoTx, Read, Remove, Rename, RkyvSpace};

pub type Contacts1 = RkyvSpace<ContactKeyV1, ContactV1>;
pub type Contacts2 = RkyvSpace<ContactKeyV1, ContactV2>;
pub type Contacts3 = RkyvSpace<ContactKeyV1, ContactV3>;
pub type Notes1 = RkyvSpace<NoteKeyV1, NoteV1>;
pub type Notes2 = RkyvSpace<NoteKeyV1, NoteV2>;
pub type Text = RkyvSpace<u32, String>;
pub type Events = RkyvSpace<u32, u64>;
pub type Labels = RkyvSpace<TagKeyV1, u32>;

/// The most an event is trimmed to
pub const MOST: u64 = 1_000_000;

/// How many notes of the contact `id` there are in `notes`, read by the contact's prefix
fn notes_of(notes: &kerros::Frozen<Notes2>, id: u32) -> anyhow::Result<u32> {
    let mut count = 0;
    for note in notes.iter_prefixed(&NoTx, id) {
        note?;
        count += 1;
    }
    Ok(count)
}

/// The history, written once per set of locks
macro_rules! history {
    (
        $(#[$l1:meta])*; $(#[$l2:meta])*; $(#[$l3:meta])*; $(#[$l4:meta])*; $(#[$l5:meta])*;
        $(#[$l6:meta])*; $(#[$l7:meta])*; $(#[$l8:meta])*; $(#[$l9:meta])*; $(#[$l10:meta])*
    ) => {
        /// Release 2: every contact gets an email, none yet
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l1])*
        pub struct AddEmails {
            #[migration(via = From)]
            contacts: Change<Contacts1, Contacts2>,
        }

        /// Release 2: a note can be pinned, and none is, in its tree of its own
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l2])*
        pub struct PinNotes {
            #[migration(via = From)]
            notes: Change<Notes1, Notes2>,
        }

        /// Release 3: the tags are labels now, which only renames them
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l3])*
        pub struct RenameTags {
            #[migration(to = "labels")]
            tags: Rename<Text>,
        }

        /// Release 3: the notes split into the pinned, in `shared`, and the rest, in a tree of their own
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l4])*
        pub struct SplitNotes {
            notes: Remove<Notes2>,
            pinned: Add<Notes2>,
            loose: Add<Notes2>,
        }

        impl Migration for SplitNotes {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    pinned: old.notes.filter_map(|_, note| Ok(note.pinned.then_some(note))),
                    loose: old.notes.filter_map(|_, note| Ok((!note.pinned).then_some(note))),
                }
            }
        }

        /// Release 4: each contact counts its notes, read from both spaces by its prefix
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l5])*
        pub struct CountNotes {
            contacts: Change<Contacts2, Contacts3>,
            pinned: Read<Notes2>,
            loose: Read<Notes2>,
        }

        impl Migration for CountNotes {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    contacts: old.contacts.map(|key, contact| {
                        Ok(ContactV3 {
                            name: contact.name,
                            email: contact.email,
                            org: None,
                            notes: notes_of(&old.pinned, key.id)? + notes_of(&old.loose, key.id)?,
                        })
                    }),
                }
            }
        }

        /// Release 4: events trimmed, and the old ones dropped
        #[derive(kerros::Migration)]
        #[migration(group = archive)]
        $(#[$l6])*
        pub struct TrimEvents {
            events: Change<Events, Events>,
            old: Discard<Events>,
        }

        impl Migration for TrimEvents {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    events: old.events.map(|_, event| Ok(event.min(MOST))),
                }
            }
        }

        /// Release 5: the labels keyed by their text, the first id of each text kept
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l7])*
        pub struct LabelsByName {
            labels: Change<Text, Labels>,
        }

        impl Migration for LabelsByName {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    labels: old
                        .labels
                        .rekey(|id, label| Ok((TagKeyV1 { name: label }, id)))
                        .on_collision(Collision::Merge(Box::new(|_, first, _| Ok(first)))),
                }
            }
        }

        /// Release 5: the loose notes folded back into the pinned, a pinned one kept over a loose one with its key
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l8])*
        pub struct FoldLooseNotes {
            pinned: Change<Notes2, Notes2>,
            loose: Remove<Notes2>,
        }

        impl Migration for FoldLooseNotes {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    pinned: old
                        .pinned
                        .copy()
                        .chain(old.loose.copy())
                        .on_collision(Collision::Merge(Box::new(|_, pinned, _| Ok(pinned)))),
                }
            }
        }

        /// Release 6: the events are the history now
        #[derive(kerros::Migration)]
        #[migration(group = archive)]
        $(#[$l9])*
        pub struct RenameEvents {
            #[migration(to = "history")]
            events: Rename<Events>,
        }

        /// Release 6: every contact gets an organization by its id
        #[derive(kerros::Migration)]
        #[migration(group = app)]
        $(#[$l10])*
        pub struct AssignOrgs {
            contacts: Change<Contacts3, Contacts3>,
        }

        impl Migration for AssignOrgs {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                Self::New {
                    contacts: old.contacts.map(|key, contact| {
                        Ok(ContactV3 {
                            org: Some(key.id % 7),
                            ..contact
                        })
                    }),
                }
            }
        }
    };
}

pub mod drafts {
    use super::*;

    history!(;;;;;;;;;);
}

/// The history as each release after the one that wrote a migration has it, locked
pub mod locked {
    use kerros::testkit::{DeclarationHash, Identity};

    use super::*;

    history!(
        #[locked(hash = AddEmails::DECLARATION_HASH, after = none)];
        #[locked(hash = PinNotes::DECLARATION_HASH, after = AddEmails::IDENTITY)];
        #[locked(hash = RenameTags::DECLARATION_HASH, after = PinNotes::IDENTITY)];
        #[locked(hash = SplitNotes::DECLARATION_HASH, after = RenameTags::IDENTITY)];
        #[locked(hash = CountNotes::DECLARATION_HASH, after = SplitNotes::IDENTITY)];
        #[locked(hash = TrimEvents::DECLARATION_HASH, after = CountNotes::IDENTITY)];
        #[locked(hash = LabelsByName::DECLARATION_HASH, after = TrimEvents::IDENTITY)];
        #[locked(hash = FoldLooseNotes::DECLARATION_HASH, after = LabelsByName::IDENTITY)];
        #[locked(hash = RenameEvents::DECLARATION_HASH, after = FoldLooseNotes::IDENTITY)];
        #[locked(hash = AssignOrgs::DECLARATION_HASH, after = RenameEvents::IDENTITY)]
    );
}

/// The history's migrations by the position a store that ran them is at, from 1
pub const NAMES: [&str; 11] = [
    "",
    "AddEmails",
    "PinNotes",
    "RenameTags",
    "SplitNotes",
    "CountNotes",
    "TrimEvents",
    "LabelsByName",
    "FoldLooseNotes",
    "RenameEvents",
    "AssignOrgs",
];

/// The history's declarations, in order
fn declarations() -> [MigrationDecl; 10] {
    use drafts::*;
    [
        AddEmails::DECLARATION,
        PinNotes::DECLARATION,
        RenameTags::DECLARATION,
        SplitNotes::DECLARATION,
        CountNotes::DECLARATION,
        TrimEvents::DECLARATION,
        LabelsByName::DECLARATION,
        FoldLooseNotes::DECLARATION,
        RenameEvents::DECLARATION,
        AssignOrgs::DECLARATION,
    ]
}

/// The identity a store records once it ran the history to `position`, or none at 0
pub fn identity(position: usize) -> Option<u128> {
    declarations()[..position].iter().fold(None, |before, migration| Some(migration.identity(before)))
}

/// The position a store whose last migration has `identity` is at, if it's one of the history's
pub fn position_of(identity: Option<u128>) -> Option<usize> {
    (0..NAMES.len()).find(|position| self::identity(*position) == identity)
}
