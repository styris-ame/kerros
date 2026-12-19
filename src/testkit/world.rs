//! The world every suite shares: keys and values in three versions each with the conversions between them, a
//! derivation, schemas of two groups with composite, dedicated and derived spaces, and migrations between them.
//!
//! Each version changes its type's layout, so each has a hash of its own. `From` goes forward from every version but
//! `NoteV2`, whose step to `NoteV3` is a `TryFrom` that fails on an empty note, for migrations whose conversion fails.

use anyhow::{Result, bail};
use migrateable::HashedTypeDef;

#[cfg(not(trybuild))]
use crate::{Add, Change, Collision, Migration, Remove};
use crate::{AliasSpace, BlobOptions, Dedicated, LargeBlobSpace, RkyvSpace, Schema, SearchSpace, Slice, SpaceGroup, StoreSpace};

/// Keys: storekey-encoded, owned, and ordered as they're stored
macro_rules! keys {
    ($($(#[doc = $doc:literal])* $name:ident { $($field:ident: $ty:ty),* $(,)? })*) => {
        $(
            $(#[doc = $doc])*
            #[derive(
                storekey::Encode,
                storekey::BorrowDecode,
                crate::SpaceKey,
                HashedTypeDef,
                zerompk::ToMessagePack,
                zerompk::FromMessagePack,
                specta::Type,
                Clone,
                Debug,
                PartialEq,
                Eq,
                PartialOrd,
                Ord,
                Hash,
            )]
            pub struct $name {
                $(pub $field: $ty,)*
            }
        )*
    };
}

/// Values: stored with rkyv
macro_rules! values {
    ($($(#[doc = $doc:literal])* $name:ident { $($field:ident: $ty:ty),* $(,)? })*) => {
        $(
            $(#[doc = $doc])*
            #[derive(
                rkyv::Archive,
                rkyv::Serialize,
                rkyv::Deserialize,
                HashedTypeDef,
                zerompk::ToMessagePack,
                zerompk::FromMessagePack,
                specta::Type,
                Clone,
                Debug,
                PartialEq,
                Eq,
                PartialOrd,
                Ord,
                Hash,
            )]
            pub struct $name {
                $(pub $field: $ty,)*
            }
        )*
    };
}

keys! {
    ContactKeyV1 { id: u32 }
    /// Widened
    ContactKeyV2 { id: u64 }
    /// Grouped by organization
    ContactKeyV3 { org: u16, id: u64 }

    NoteKeyV1 { contact: u32, at: u64 }
    NoteKeyV2 { contact: u64, at: u64 }
    /// Notes at the same moment told apart
    NoteKeyV3 { contact: u64, at: u64, seq: u16 }

    OrgKeyV1 { id: u16 }
    OrgKeyV2 { id: u32 }
    OrgKeyV3 { region: u8, id: u32 }

    TagKeyV1 { name: String }
    TagKeyV2 { kind: u8, name: String }
    TagKeyV3 { kind: u8, name: String, scope: u16 }

    /// A contact's name, for the derived name index
    NameKeyV1 { name: String, contact: u32 }
}

values! {
    ContactV1 { name: String }
    ContactV2 { name: String, email: Option<String> }
    ContactV3 { name: String, email: Option<String>, org: Option<u32>, notes: u32 }

    NoteV1 { text: String }
    NoteV2 { text: String, pinned: bool }
    NoteV3 { text: String, pinned: bool, words: u32 }

    OrgV1 { name: String }
    OrgV2 { name: String, region: u8 }
    OrgV3 { name: String, region: u8, size: u32 }

    TagV1 { label: String }
    TagV2 { label: String, color: u32 }
    TagV3 { label: String, color: u32, uses: u64 }
}

impl From<ContactKeyV1> for ContactKeyV2 {
    fn from(key: ContactKeyV1) -> Self {
        Self {
            id: key.id.into(),
        }
    }
}

impl From<ContactKeyV2> for ContactKeyV3 {
    fn from(key: ContactKeyV2) -> Self {
        Self {
            org: 0,
            id: key.id,
        }
    }
}

impl From<NoteKeyV1> for NoteKeyV2 {
    fn from(key: NoteKeyV1) -> Self {
        Self {
            contact: key.contact.into(),
            at: key.at,
        }
    }
}

impl From<NoteKeyV2> for NoteKeyV3 {
    fn from(key: NoteKeyV2) -> Self {
        Self {
            contact: key.contact,
            at: key.at,
            seq: 0,
        }
    }
}

impl From<OrgKeyV1> for OrgKeyV2 {
    fn from(key: OrgKeyV1) -> Self {
        Self {
            id: key.id.into(),
        }
    }
}

impl From<OrgKeyV2> for OrgKeyV3 {
    fn from(key: OrgKeyV2) -> Self {
        Self {
            region: 0,
            id: key.id,
        }
    }
}

impl From<TagKeyV1> for TagKeyV2 {
    fn from(key: TagKeyV1) -> Self {
        Self {
            kind: 0,
            name: key.name,
        }
    }
}

impl From<TagKeyV2> for TagKeyV3 {
    fn from(key: TagKeyV2) -> Self {
        Self {
            kind: key.kind,
            name: key.name,
            scope: 0,
        }
    }
}

impl From<ContactV1> for ContactV2 {
    fn from(contact: ContactV1) -> Self {
        Self {
            name: contact.name,
            email: None,
        }
    }
}

impl From<ContactV2> for ContactV3 {
    fn from(contact: ContactV2) -> Self {
        Self {
            name: contact.name,
            email: contact.email,
            org: None,
            notes: 0,
        }
    }
}

impl From<NoteV1> for NoteV2 {
    fn from(note: NoteV1) -> Self {
        Self {
            text: note.text,
            pinned: false,
        }
    }
}

impl TryFrom<NoteV2> for NoteV3 {
    type Error = anyhow::Error;

    fn try_from(note: NoteV2) -> Result<Self> {
        if note.text.is_empty() {
            bail!("A note can't be empty");
        }
        let words = note.text.split_whitespace().count().try_into()?;
        Ok(Self {
            text: note.text,
            pinned: note.pinned,
            words,
        })
    }
}

impl From<OrgV1> for OrgV2 {
    fn from(org: OrgV1) -> Self {
        Self {
            name: org.name,
            region: 0,
        }
    }
}

impl From<OrgV2> for OrgV3 {
    fn from(org: OrgV2) -> Self {
        Self {
            name: org.name,
            region: org.region,
            size: 0,
        }
    }
}

impl From<TagV1> for TagV2 {
    fn from(tag: TagV1) -> Self {
        Self {
            label: tag.label,
            color: 0,
        }
    }
}

impl From<TagV2> for TagV3 {
    fn from(tag: TagV2) -> Self {
        Self {
            label: tag.label,
            color: tag.color,
            uses: 0,
        }
    }
}

/// What builds the derived spaces of contacts: their name index and their search documents
pub struct ContactNamesV1;

impl migrateable::Derivation for ContactNamesV1 {
    const NAME: &'static str = "ContactNamesV1";
    const FINGERPRINT: u128 = 1;
}

/// The settings of a dedicated tree of rows
pub fn dedicated() -> Dedicated {
    Dedicated::new(1024 * 1024)
}

/// The settings of a blob space's chunks
pub fn chunks() -> Dedicated {
    dedicated().blob(BlobOptions::default())
}

#[derive(SpaceGroup)]
pub struct ContactSpacesV1 {
    pub contacts: RkyvSpace<ContactKeyV1, ContactV1>,
    #[space(options = dedicated())]
    pub notes: RkyvSpace<NoteKeyV1, NoteV1>,
    pub tags: RkyvSpace<TagKeyV1, TagV1>,
    #[space(options = chunks())]
    pub attachments: LargeBlobSpace<u32>,
    #[space(derived_by = ContactNamesV1)]
    pub names: StoreSpace<NameKeyV1, Slice>,
    #[space(derived_by = ContactNamesV1)]
    pub search: SearchSpace<[u8; 16]>,
}

#[derive(SpaceGroup)]
pub struct OrgSpacesV1 {
    pub orgs: RkyvSpace<OrgKeyV1, OrgV1>,
    pub by_name: AliasSpace<String, OrgKeyV1>,
    #[space(options = dedicated())]
    pub logos: StoreSpace<OrgKeyV1, Slice>,
}

/// A schema of the one group `test`, for a suite to open any group it declares as a store of its own
#[derive(Schema)]
#[schema(migrations = [])]
pub struct Solo<G> {
    pub test: G,
}

/// The world's first schema, with no migrations
#[derive(Schema)]
pub struct WorldV1 {
    pub contacts: ContactSpacesV1,
    pub orgs: OrgSpacesV1,
}

#[derive(SpaceGroup)]
pub struct RegionSpacesV1 {
    pub regions: RkyvSpace<u8, String>,
}

/// [`WorldV1`] with a group of spaces added, which needs no migration
#[derive(Schema)]
pub struct WorldV1WithRegions {
    pub contacts: ContactSpacesV1,
    pub orgs: OrgSpacesV1,
    pub regions: RegionSpacesV1,
}

// trybuild builds kerros with `--cfg trybuild` for its compile-fail cases, whose messages would otherwise list the
// testkit's own migrations and the users' types among the types that implement the migration and key traits
#[cfg(not(trybuild))]
pub use history::*;
#[cfg(not(trybuild))]
pub use users::*;

/// Users, and the contacts each has pinned: embedded in the user, or a space of their own keyed by user then contact
#[cfg(not(trybuild))]
mod users {
    use super::*;

    keys! {
        UserKeyV1 { id: u32 }
        PinKeyV1 { user: u32, contact: u32 }
    }

    values! {
        UserV1 { name: String }
        /// With the contacts pinned, in the order they were pinned
        UserV2 { name: String, pinned: Vec<u32> }
    }
}

/// Migrations between the world's schemas, and the schemas after them
#[cfg(not(trybuild))]
mod history {
    use super::*;

    /// Every contact gets an email, empty
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct AddEmails {
        #[migration(via = From)]
        contacts: Change<RkyvSpace<ContactKeyV1, ContactV1>, RkyvSpace<ContactKeyV1, ContactV2>>,
    }

    /// Every note can be pinned, and none is
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct PinNotes {
        #[migration(via = From)]
        notes: Change<RkyvSpace<NoteKeyV1, NoteV1>, RkyvSpace<NoteKeyV1, NoteV2>>,
    }

    #[derive(SpaceGroup)]
    pub struct ContactSpacesV2 {
        pub contacts: RkyvSpace<ContactKeyV1, ContactV2>,
        #[space(options = dedicated())]
        pub notes: RkyvSpace<NoteKeyV1, NoteV1>,
        pub tags: RkyvSpace<TagKeyV1, TagV1>,
        #[space(options = chunks())]
        pub attachments: LargeBlobSpace<u32>,
        #[space(derived_by = ContactNamesV1)]
        pub names: StoreSpace<NameKeyV1, Slice>,
        #[space(derived_by = ContactNamesV1)]
        pub search: SearchSpace<[u8; 16]>,
    }

    #[derive(SpaceGroup)]
    pub struct ContactSpacesV3 {
        pub contacts: RkyvSpace<ContactKeyV1, ContactV2>,
        #[space(options = dedicated())]
        pub notes: RkyvSpace<NoteKeyV1, NoteV2>,
        pub tags: RkyvSpace<TagKeyV1, TagV1>,
        #[space(options = chunks())]
        pub attachments: LargeBlobSpace<u32>,
        #[space(derived_by = ContactNamesV1)]
        pub names: StoreSpace<NameKeyV1, Slice>,
        #[space(derived_by = ContactNamesV1)]
        pub search: SearchSpace<[u8; 16]>,
    }

    /// [`WorldV1`] after [`AddEmails`]
    #[derive(Schema)]
    #[schema(migrations = [AddEmails])]
    pub struct WorldV2 {
        pub contacts: ContactSpacesV2,
        pub orgs: OrgSpacesV1,
    }

    /// [`WorldV2`] after [`PinNotes`], whose notes live in a tree of their own
    #[derive(Schema)]
    #[schema(migrations = [AddEmails, PinNotes])]
    pub struct WorldV3 {
        pub contacts: ContactSpacesV3,
        pub orgs: OrgSpacesV1,
    }

    /// Contacts rekeyed by wider ids, whose keys may collide, though these never do
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct WidenContactKeys {
        contacts: Change<RkyvSpace<ContactKeyV1, ContactV1>, RkyvSpace<ContactKeyV2, ContactV2>>,
    }

    impl Migration for WidenContactKeys {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                contacts: old.contacts.rekey(|key, contact| Ok((key.into(), contact.into()))).on_collision(Collision::Fail),
            }
        }
    }

    /// Notes split into the pinned and the rest, read in one pass
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct SplitPinnedNotes {
        notes: Remove<RkyvSpace<NoteKeyV1, NoteV2>>,
        pinned: Add<RkyvSpace<NoteKeyV1, NoteV2>>,
        loose: Add<RkyvSpace<NoteKeyV1, NoteV2>>,
    }

    impl Migration for SplitPinnedNotes {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                pinned: old.notes.filter_map(|_, note| Ok(note.pinned.then_some(note))),
                loose: old.notes.filter_map(|_, note| Ok((!note.pinned).then_some(note))),
            }
        }
    }
}

/// The contact `id`
pub fn contact(id: u32) -> (ContactKeyV1, ContactV1) {
    (
        ContactKeyV1 {
            id,
        },
        ContactV1 {
            name: format!("Contact {id}"),
        },
    )
}

/// `count` notes of the contact `contact`
pub fn notes(contact: u32, count: u64) -> impl Iterator<Item = (NoteKeyV1, NoteV1)> {
    (0..count).map(move |at| {
        let text = format!("Note {at} of {contact}");
        (
            NoteKeyV1 {
                contact,
                at,
            },
            NoteV1 {
                text,
            },
        )
    })
}
