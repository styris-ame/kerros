//! Migrations as an app declares them, and what `#[derive(Migration)]` makes of them

use kerros::prelude::*;
use kerros::{
    Add, Build, Change, Collision, Discard, Frozen, LargeBlobSpace, Lock, Migration, MigrationSpaces, NoTx, OpDecl, OpKind, Read,
    Remove, Rename, RkyvSpace, SpaceType, StoreSpace, TypeDecl, Via,
};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddRememberMe {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct SplitTags {
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
    flags: Add<RkyvSpace<u32, bool>>,
}

impl Migration for SplitTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old
                .labels
                .filter_rekey(|id, label| Ok(label.strip_prefix("tag:").map(|tag| (id, tag.to_owned()))))
                .on_collision(Collision::Fail),
            flags: old.labels.filter_map(|_, label| Ok((label == "flag").then_some(true))),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ContactRegions {
    orgs: Read<RkyvSpace<u32, String>>,
    #[migration(space = "email/messages")]
    messages: Read<StoreSpace<u32, kerros::Slice>>,
    contacts: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, (u64, bool)>>,
}

impl Migration for ContactRegions {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|id, contact| Ok((contact, old.messages.contains_key(&NoTx, id)?))),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    #[migration(to = "people/notes")]
    notes: Rename<StoreSpace<u32, kerros::Slice>>,
}

#[derive(Migration)]
#[migration(group = users)]
pub struct PinsIntoUsers {
    users: Change<RkyvSpace<u32, String>, RkyvSpace<u32, (String, bool)>>,
    #[migration(space = "contacts/pins")]
    pins: Remove<RkyvSpace<u32, bool>>,
}

impl Migration for PinsIntoUsers {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old.users.map(|id, name| Ok((name, old.pins.contains_key(&NoTx, id)?))).consuming(&old.pins),
        }
    }
}

/// Every field gives a full name, so it needs no group
#[derive(Migration)]
pub struct DropAttachments {
    #[migration(space = "contacts/attachments")]
    attachments: Discard<LargeBlobSpace<u32>>,
    #[migration(space = "contacts/drafts")]
    drafts: Discard<RkyvSpace<u32, String>>,
    #[migration(space = "contacts/sizes", via = TryFrom)]
    sizes: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, u32>>,
}

fn op(migration: &[OpDecl], space: &str) -> OpDecl {
    *migration.iter().find(|op| op.space == space).unwrap_or_else(|| panic!("no `{space}`"))
}

fn spaces(ops: &[OpDecl]) -> Vec<&str> {
    ops.iter().map(|op| op.space).collect()
}

#[test]
fn a_migration_declares_each_space_by_its_full_name_in_order() {
    let split = SplitTags::DECLARATION;
    assert_eq!((split.name, split.group, split.lock), ("SplitTags", Some("contacts"), Lock::Unlocked));
    assert_eq!(split.path, "testkit::migrations::declarations::SplitTags");
    assert_eq!(restated::Split::DECLARATION.path, "testkit::migrations::declarations::restated::Split");
    assert_eq!(spaces(split.ops), ["contacts/flags", "contacts/labels", "contacts/tags"]);
    assert_eq!(
        op(split.ops, "contacts/labels"),
        OpDecl {
            kind: OpKind::Remove,
            field: "labels",
            space: "contacts/labels",
            old_type: Some(TypeDecl {
                hash: RkyvSpace::<u32, String>::HASH,
                type_text: "RkyvSpace<u32, String>",
            }),
            new_type: None,
            to: None,
            via: Via::None,
            variants: &[],
        }
    );
    let tags = op(split.ops, "contacts/tags");
    assert_eq!(
        (tags.kind, tags.old_type, tags.new_type.map(|new| new.hash)),
        (OpKind::Add, None, Some(RkyvSpace::<u32, String>::HASH))
    );

    let regions = ContactRegions::DECLARATION;
    assert_eq!(spaces(regions.ops), ["contacts/contacts", "contacts/orgs", "email/messages"]);
    assert_eq!(op(regions.ops, "email/messages").field, "messages");
    let contacts = op(regions.ops, "contacts/contacts");
    assert_eq!(contacts.kind, OpKind::Change);
    assert_eq!(contacts.old_type.unwrap().type_text, "RkyvSpace<u32, u64>");
    assert_eq!(contacts.new_type.unwrap().type_text, "RkyvSpace<u32, (u64, bool)>");

    let renamed = RenameOrgs::DECLARATION.ops;
    assert_eq!(op(renamed, "contacts/orgs").to, Some("contacts/organizations"));
    assert_eq!(op(renamed, "contacts/notes").to, Some("people/notes"));
    assert_eq!(op(renamed, "contacts/notes").old_type.unwrap().hash, StoreSpace::<u32, kerros::Slice>::HASH);

    assert_eq!(op(AddRememberMe::DECLARATION.ops, "contacts/contacts").via, Via::From);
    let dropped = DropAttachments::DECLARATION;
    assert_eq!(dropped.group, None);
    assert_eq!(spaces(dropped.ops), ["contacts/attachments", "contacts/drafts", "contacts/sizes"]);
    assert_eq!(op(dropped.ops, "contacts/attachments").old_type.unwrap().hash, LargeBlobSpace::<u32>::HASH);
    assert_eq!(op(dropped.ops, "contacts/sizes").via, Via::TryFrom);
    assert_eq!(op(PinsIntoUsers::DECLARATION.ops, "contacts/pins").kind, OpKind::Remove);
}

/// Declarations like the ones above: the same ones under other names, in another module and order, written another way,
/// and ones that each differ in one thing
mod restated {
    use kerros::{Add, Build, Change, Discard, Migration, Read, Remove, Rename, RkyvSpace, StoreSpace};

    /// Documented, with another builder
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Split {
        /// Flags have a space of their own now
        flags: Add<RkyvSpace<u32, bool>>,
        tags: Add<RkyvSpace<u32, String>>,
        labels: Remove<RkyvSpace<u32, String>>,
    }

    impl Migration for Split {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                flags: Build::empty().consuming(&old.labels),
                tags: old.labels.map(|_, label| Ok(label)),
            }
        }
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct SplitDiscardingLabels {
        labels: Discard<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        flags: Add<RkyvSpace<u32, bool>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct SplitReadingOrgs {
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        flags: Add<RkyvSpace<u32, bool>>,
        orgs: Read<RkyvSpace<u32, String>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct AddRememberMeByHand {
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct ForgetRememberMe {
        #[migration(via = TryFrom)]
        contacts: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, u32>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct RenameOrgsByFullName {
        #[migration(to = "people/notes")]
        notes: Rename<StoreSpace<u32, kerros::Slice>>,
        #[migration(to = "contacts/organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct RenameOrgsElsewhere {
        #[migration(to = "companies")]
        orgs: Rename<RkyvSpace<u32, String>>,
        #[migration(to = "people/notes")]
        notes: Rename<StoreSpace<u32, kerros::Slice>>,
    }

    #[derive(Migration)]
    pub struct SplitByFullName {
        #[migration(space = "contacts/labels")]
        labels: Remove<RkyvSpace<u32, String>>,
        #[migration(space = "contacts/tags")]
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(space = "contacts/flags")]
        flags: Add<RkyvSpace<u32, bool>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct SplitOtherTypes {
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        flags: Add<RkyvSpace<u32, u8>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct SplitIntoOthers {
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        markers: Add<RkyvSpace<u32, bool>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct AddRememberMeTried {
        #[migration(via = TryFrom)]
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }
}

#[test]
fn the_declaration_hash_covers_what_is_declared_and_nothing_else() {
    let hash = SplitTags::DECLARATION.hash;
    assert_eq!(hash, restated::Split::DECLARATION.hash, "renamed, moved, reordered, documented, built another way");
    assert_eq!(hash, restated::SplitByFullName::DECLARATION.hash, "full names instead of a group");
    assert_eq!(RenameOrgs::DECLARATION.hash, restated::RenameOrgsByFullName::DECLARATION.hash, "a full `to`");

    assert_ne!(hash, restated::SplitDiscardingLabels::DECLARATION.hash, "another op");
    assert_ne!(hash, restated::SplitReadingOrgs::DECLARATION.hash, "an op more");
    assert_ne!(hash, restated::SplitIntoOthers::DECLARATION.hash, "another space");
    assert_ne!(hash, restated::SplitOtherTypes::DECLARATION.hash, "another type");
    assert_ne!(RenameOrgs::DECLARATION.hash, restated::RenameOrgsElsewhere::DECLARATION.hash, "another `to`");
    let remember_me = AddRememberMe::DECLARATION.hash;
    assert_ne!(remember_me, restated::AddRememberMeTried::DECLARATION.hash, "another `via`");
    assert_ne!(remember_me, restated::AddRememberMeByHand::DECLARATION.hash, "a builder instead of `via`");
    let tried = restated::AddRememberMeTried::DECLARATION.hash;
    assert_ne!(tried, restated::ForgetRememberMe::DECLARATION.hash, "the old and new types swapped");
}

/// `Old` holds a frozen space for everything the migration reads, `New` a builder per new space, and a migration with
/// none gets its `build` from the derive
#[test]
fn the_derive_generates_what_build_takes_and_gives() {
    fn frozen<S>(_: &Frozen<S>) {}
    fn builds<K, V>(_: &Build<'_, K, V>) {}

    let _old = |old: &<DropAttachments as MigrationSpaces>::Old| {
        let () = old.attachments;
        frozen::<RkyvSpace<u32, String>>(&old.drafts);
        frozen::<RkyvSpace<u32, u64>>(&old.sizes);
    };
    let _new = |new: &<SplitTags as MigrationSpaces>::New<'_>| {
        builds::<u32, String>(&new.tags);
        builds::<u32, bool>(&new.flags);
    };
    let _: fn(&<RenameOrgs as MigrationSpaces>::Old) = RenameOrgs::build;
    let _: fn(&<AddRememberMe as MigrationSpaces>::Old) = AddRememberMe::build;
    let _: fn(&<DropAttachments as MigrationSpaces>::Old) = DropAttachments::build;
}
