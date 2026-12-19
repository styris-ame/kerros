//! What a migration's declaration holds, and what its declaration hash covers: each op's kind, space, types, `to` and
//! `via`, and never the struct's name or path, the order of its fields, its builders or its docs

use kerros::testkit::DeclarationHash;
use kerros::{
    Add, Build, Change, Discard, Lock, Migration, MigrationDecl, MigrationSpaces, OpDecl, OpKind, Read, Remove, Rename,
    RkyvSpace, Slice, SpaceType, StoreSpace, TypeDecl, Via,
};

/// The migration every other one here is compared with: one op of each kind, a `via`, a `to` and a space of another
/// group
#[derive(Migration)]
#[migration(group = contacts)]
pub struct Base {
    #[migration(via = From)]
    counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    notes: Discard<RkyvSpace<u32, bool>>,
    #[migration(space = "email/messages")]
    messages: Read<StoreSpace<u32, Slice>>,
}

impl Migration for Base {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.labels.map(|_, label| Ok(label)),
        }
    }
}

/// The ones that only differ from [`Base`] in what the hash leaves out
mod same {
    use super::*;

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Renamed {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    }

    /// [`Base`] moved to another module, name and all
    pub mod moved {
        use super::*;

        #[derive(Migration)]
        #[migration(group = contacts)]
        pub struct Base {
            #[migration(via = From)]
            counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
            labels: Remove<RkyvSpace<u32, String>>,
            tags: Add<RkyvSpace<u32, String>>,
            #[migration(to = "organizations")]
            orgs: Rename<RkyvSpace<u32, String>>,
            notes: Discard<RkyvSpace<u32, bool>>,
            #[migration(space = "email/messages")]
            messages: Read<StoreSpace<u32, Slice>>,
        }
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Reordered {
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        labels: Remove<RkyvSpace<u32, String>>,
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Builder {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    }

    impl Migration for Builder {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: old.labels.filter_map(|_, label| Ok((!label.is_empty()).then(|| label.trim().to_owned()))),
            }
        }
    }

    /// Takes the labels over by `.consuming` rather than as its source
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Consuming {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    }

    impl Migration for Consuming {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                tags: Build::empty().consuming(&old.labels),
            }
        }
    }

    /// Documented, and with public fields
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Documented {
        /// Contacts' counts, widened
        #[migration(via = From)]
        pub counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        /// Split into tags
        pub labels: Remove<RkyvSpace<u32, String>>,
        pub tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        pub orgs: Rename<RkyvSpace<u32, String>>,
        pub notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        pub messages: Read<StoreSpace<u32, Slice>>,
    }

    /// No group, every field and `to` named in full
    #[derive(Migration)]
    pub struct FullNames {
        #[migration(via = From, space = "contacts/counts")]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        #[migration(space = "contacts/labels")]
        labels: Remove<RkyvSpace<u32, String>>,
        #[migration(space = "contacts/tags")]
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(space = "contacts/orgs", to = "contacts/organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        #[migration(space = "contacts/notes")]
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    }

    /// The same spaces through other fields' names
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct OtherFields {
        #[migration(via = From, space = "contacts/counts")]
        tallies: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        mail: Read<StoreSpace<u32, Slice>>,
    }
}

/// Each differs from [`Base`] in one thing the hash covers
mod changed {
    use super::*;

    /// Declares a migration through a macro whose caller writes the fields, as an app's own macros might. The derive
    /// once mixed its own hygiene with theirs, so this didn't compile.
    macro_rules! base_but {
        ($name:ident { $($fields:tt)* }) => {
            #[derive(Migration)]
            #[migration(group = contacts)]
            pub struct $name {
                $($fields)*
            }
        };
    }

    base_but!(ReadDiscarded {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Discard<StoreSpace<u32, Slice>>,
    });

    base_but!(DiscardRemoved {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Remove<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(DiscardRead {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Read<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(RemoveDiscarded {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Discard<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(AddChanged {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Change<RkyvSpace<u32, String>, RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(RenameRead {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        orgs: Read<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(OneMore {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
        flags: Read<RkyvSpace<u32, bool>>,
    });

    base_but!(OneLess {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(OtherSpace {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        drafts: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(OtherGroupSpace {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/archive")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    /// Every field's space in another group
    #[derive(Migration)]
    #[migration(group = people)]
    pub struct OtherGroup {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    }

    base_but!(RemovedType {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u64, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(ReadType {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<RkyvSpace<u32, String>>,
    });

    base_but!(ChangedOldType {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u16>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(ChangedNewType {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u128>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(AddedType {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, Vec<u8>>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(AddedKind {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<StoreSpace<u32, Slice>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(OtherTo {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "companies")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(ToOtherGroup {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "orgs/organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(ViaTryFrom {
        #[migration(via = TryFrom)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });

    base_but!(NoVia {
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        labels: Remove<RkyvSpace<u32, String>>,
        tags: Add<RkyvSpace<u32, String>>,
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
        notes: Discard<RkyvSpace<u32, bool>>,
        #[migration(space = "email/messages")]
        messages: Read<StoreSpace<u32, Slice>>,
    });
}

const fn hash<M: DeclarationHash>() -> u128 {
    M::DECLARATION_HASH
}

#[test]
fn the_declaration_hash_leaves_out_what_a_migration_is_called_and_how_it_builds() {
    let base = hash::<Base>();
    for (what, other) in [
        ("renaming the struct", hash::<same::Renamed>()),
        ("moving it to another module", hash::<same::moved::Base>()),
        ("reordering its fields", hash::<same::Reordered>()),
        ("changing its builder", hash::<same::Builder>()),
        ("taking a source over with `.consuming`", hash::<same::Consuming>()),
        ("docs and public fields", hash::<same::Documented>()),
        ("naming every space in full", hash::<same::FullNames>()),
        ("naming spaces through other fields", hash::<same::OtherFields>()),
    ] {
        assert_eq!(other, base, "{what} changed the declaration hash");
    }
}

#[test]
fn the_declaration_hash_covers_every_op_its_spaces_types_to_and_via() {
    let changed = [
        ("a `Read` made a `Discard`", hash::<changed::ReadDiscarded>()),
        ("a `Discard` made a `Remove`", hash::<changed::DiscardRemoved>()),
        ("a `Discard` made a `Read`", hash::<changed::DiscardRead>()),
        ("a `Remove` made a `Discard`", hash::<changed::RemoveDiscarded>()),
        ("an `Add` made a `Change`", hash::<changed::AddChanged>()),
        ("a `Rename` made a `Read`", hash::<changed::RenameRead>()),
        ("one more op", hash::<changed::OneMore>()),
        ("one op less", hash::<changed::OneLess>()),
        ("another space", hash::<changed::OtherSpace>()),
        ("a space of another group", hash::<changed::OtherGroupSpace>()),
        ("another group", hash::<changed::OtherGroup>()),
        ("a removed space's type", hash::<changed::RemovedType>()),
        ("a read space's type", hash::<changed::ReadType>()),
        ("a change's old type", hash::<changed::ChangedOldType>()),
        ("a change's new type", hash::<changed::ChangedNewType>()),
        ("an added space's type", hash::<changed::AddedType>()),
        ("an added space of another kind", hash::<changed::AddedKind>()),
        ("another `to`", hash::<changed::OtherTo>()),
        ("a `to` in another group", hash::<changed::ToOtherGroup>()),
        ("`via = TryFrom`", hash::<changed::ViaTryFrom>()),
        ("no `via`", hash::<changed::NoVia>()),
    ];
    let base = hash::<Base>();
    for (what, hash) in changed {
        assert_ne!(hash, base, "{what} left the declaration hash as it was");
    }
    for (index, (what, hash)) in changed.iter().enumerate() {
        for (other, other_hash) in &changed[index + 1..] {
            assert_ne!(hash, other_hash, "{what} and {other} hash the same");
        }
    }
}

fn type_decl<S: SpaceType>(type_text: &'static str) -> Option<TypeDecl> {
    Some(TypeDecl {
        hash: S::HASH,
        type_text,
    })
}

#[test]
fn a_declaration_holds_each_op_by_full_name_in_order() {
    let text = "RkyvSpace<u32, String>";
    let op = |kind, field, space| OpDecl {
        kind,
        field,
        space,
        old_type: type_decl::<RkyvSpace<u32, String>>(text),
        new_type: None,
        to: None,
        via: Via::None,
        variants: &[],
    };
    let declaration = Base::DECLARATION;
    let ops = [
        OpDecl {
            kind: OpKind::Change,
            field: "counts",
            space: "contacts/counts",
            old_type: type_decl::<RkyvSpace<u32, u32>>("RkyvSpace<u32, u32>"),
            new_type: type_decl::<RkyvSpace<u32, u64>>("RkyvSpace<u32, u64>"),
            to: None,
            via: Via::From,
            variants: &[],
        },
        op(OpKind::Remove, "labels", "contacts/labels"),
        OpDecl {
            old_type: type_decl::<RkyvSpace<u32, bool>>("RkyvSpace<u32, bool>"),
            ..op(OpKind::Discard, "notes", "contacts/notes")
        },
        OpDecl {
            to: Some("contacts/organizations"),
            ..op(OpKind::Rename, "orgs", "contacts/orgs")
        },
        OpDecl {
            old_type: None,
            new_type: type_decl::<RkyvSpace<u32, String>>(text),
            ..op(OpKind::Add, "tags", "contacts/tags")
        },
        OpDecl {
            old_type: type_decl::<StoreSpace<u32, Slice>>("StoreSpace<u32, Slice>"),
            ..op(OpKind::Read, "messages", "email/messages")
        },
    ];
    assert_eq!(declaration.ops, ops);
    assert_eq!(
        declaration,
        MigrationDecl {
            name: "Base",
            path: concat!(module_path!(), "::Base"),
            group: Some("contacts"),
            ops: declaration.ops,
            hash: hash::<Base>(),
            lock: Lock::Unlocked,
        }
    );
    assert_eq!(same::moved::Base::DECLARATION.path, concat!(module_path!(), "::same::moved::Base"));
    assert_eq!(same::FullNames::DECLARATION.group, None);
    assert_eq!(same::FullNames::DECLARATION.ops, same::Documented::DECLARATION.ops, "full names resolve the same");
    assert_eq!(same::OtherFields::DECLARATION.ops[0].field, "tallies", "a field's name is kept for messages");
}
