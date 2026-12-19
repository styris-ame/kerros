//! Space hashes follow every layout change to a type wherever a space holds it, and never a rename
//!
//! Each kind hashes its kind, then its types in order.

#![allow(dead_code, reason = "the types are only hashed")]

use kerros::testkit::assert_none;
use kerros::{AliasSpace, HeldBlobSpace, LargeBlobSpace, RkyvSpace, SearchSpace, Slice, SpaceKind, SpaceType, StoreSpace};
use migrateable::{HashedTypeDef, fold_hashes};

/// The hash of a space of every kind with `T` at each place it can hold a type, by what that place is
fn placed<T: HashedTypeDef>() -> [(&'static str, u128); 11] {
    [
        ("an rkyv space's key", RkyvSpace::<T, u32>::HASH),
        ("an rkyv space's value", RkyvSpace::<u32, T>::HASH),
        ("a store space's key", StoreSpace::<T, Slice>::HASH),
        ("a store space's value", StoreSpace::<u32, T>::HASH),
        ("an alias space's key", AliasSpace::<T, u32>::HASH),
        ("an alias space's target", AliasSpace::<u32, T>::HASH),
        ("a search space's key", SearchSpace::<T>::HASH),
        ("a large blob space's key", LargeBlobSpace::<T>::HASH),
        ("a held blob space's key", HeldBlobSpace::<T, u32, u32>::HASH),
        ("a held blob space's holder", HeldBlobSpace::<u32, T, u32>::HASH),
        ("a held blob space's reason", HeldBlobSpace::<u32, u32, T>::HASH),
    ]
}

/// Each place where `changed` hashes like `base`, or unlike it when `same`
fn mismatches(what: &str, base: [(&str, u128); 11], changed: [(&str, u128); 11], same: bool) -> Vec<String> {
    base.iter()
        .zip(changed)
        .filter(|((_, base), (_, changed))| (base == changed) != same)
        .map(|((place, _), _)| {
            format!(
                "{what}, as {place}: {}",
                if same {
                    "hashes differently"
                } else {
                    "hashes the same"
                }
            )
        })
        .collect()
}

mod base {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub id: u32,
        pub name: String,
    }

    #[derive(HashedTypeDef)]
    pub enum Kind {
        Person,
        Org(u32),
    }
}

/// What isn't stored: the type's name, its docs and visibility
mod unstored {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Contact {
        pub id: u32,
        pub name: String,
    }

    /// A record
    #[derive(HashedTypeDef)]
    pub struct Record {
        /// Its id
        pub id: u32,
        name: String,
    }

    #[derive(HashedTypeDef)]
    pub enum Category {
        Person,
        Org(u32),
    }
}

mod field_retyped {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub id: u64,
        pub name: String,
    }
}

mod field_added {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub id: u32,
        pub name: String,
        pub age: u8,
    }
}

mod field_removed {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub id: u32,
    }
}

mod field_renamed {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub key: u32,
        pub name: String,
    }
}

mod fields_reordered {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub name: String,
        pub id: u32,
    }
}

mod field_wrapped {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record {
        pub id: u32,
        pub name: Option<String>,
    }
}

mod tupled {
    use super::*;

    #[derive(HashedTypeDef)]
    pub struct Record(pub u32, pub String);
}

mod repr {
    use super::*;

    #[derive(HashedTypeDef)]
    #[repr(C)]
    pub struct Record {
        pub id: u32,
        pub name: String,
    }
}

mod rkyv_attribute {
    use super::*;

    #[derive(HashedTypeDef, rkyv::Archive)]
    #[rkyv(derive(Debug))]
    pub struct Record {
        pub id: u32,
        pub name: String,
    }
}

mod rkyv_field_attribute {
    use super::*;

    #[derive(HashedTypeDef, rkyv::Archive)]
    pub struct Record {
        #[rkyv(with = rkyv::with::Skip)]
        pub id: u32,
        pub name: String,
    }
}

mod storekey_attribute {
    use super::*;

    #[derive(HashedTypeDef, storekey::Encode)]
    #[storekey(format = "()")]
    pub struct Record {
        pub id: u32,
        pub name: String,
    }
}

mod msgpack_attribute {
    use super::*;

    #[derive(HashedTypeDef, zerompk::ToMessagePack)]
    #[msgpack(map)]
    pub struct Record {
        pub id: u32,
        pub name: String,
    }
}

mod variant_added {
    use super::*;

    #[derive(HashedTypeDef)]
    pub enum Kind {
        Person,
        Org(u32),
        Group,
    }
}

mod variant_renamed {
    use super::*;

    #[derive(HashedTypeDef)]
    pub enum Kind {
        Human,
        Org(u32),
    }
}

mod variants_reordered {
    use super::*;

    #[derive(HashedTypeDef)]
    pub enum Kind {
        Org(u32),
        Person,
    }
}

mod variant_retyped {
    use super::*;

    #[derive(HashedTypeDef)]
    pub enum Kind {
        Person,
        Org(u64),
    }
}

mod discriminant {
    use super::*;

    #[derive(HashedTypeDef)]
    #[repr(u8)]
    pub enum Kind {
        Person = 1,
        Org(u32),
    }
}

#[test]
fn every_layout_change_changes_the_hash_of_every_space_holding_the_type_wherever_it_holds_it() {
    let record = placed::<base::Record>();
    let kind = placed::<base::Kind>();
    let changes = [
        ("a field retyped", record, placed::<field_retyped::Record>()),
        ("a field added", record, placed::<field_added::Record>()),
        ("a field removed", record, placed::<field_removed::Record>()),
        ("a field renamed", record, placed::<field_renamed::Record>()),
        ("fields reordered", record, placed::<fields_reordered::Record>()),
        ("a field wrapped in an option", record, placed::<field_wrapped::Record>()),
        ("named fields made a tuple", record, placed::<tupled::Record>()),
        ("a repr", record, placed::<repr::Record>()),
        ("an rkyv attribute", record, placed::<rkyv_attribute::Record>()),
        ("an rkyv attribute on a field", record, placed::<rkyv_field_attribute::Record>()),
        ("a storekey attribute", record, placed::<storekey_attribute::Record>()),
        ("a msgpack attribute", record, placed::<msgpack_attribute::Record>()),
        ("the type wrapped in an option", record, placed::<Option<base::Record>>()),
        ("the type in a vec", record, placed::<Vec<base::Record>>()),
        ("a change inside a vec of it", placed::<Vec<base::Record>>(), placed::<Vec<field_added::Record>>()),
        ("a change inside a tuple of it", placed::<(u8, base::Record)>(), placed::<(u8, field_retyped::Record)>()),
        ("a variant added", kind, placed::<variant_added::Kind>()),
        ("a variant renamed", kind, placed::<variant_renamed::Kind>()),
        ("variants reordered", kind, placed::<variants_reordered::Kind>()),
        ("a variant's field retyped", kind, placed::<variant_retyped::Kind>()),
        ("a discriminant", kind, placed::<discriminant::Kind>()),
        ("a struct made an enum", record, kind),
        ("an integer widened", placed::<u32>(), placed::<u64>()),
        ("an integer's sign", placed::<u32>(), placed::<i32>()),
        ("an array's length", placed::<[u8; 16]>(), placed::<[u8; 32]>()),
        ("an array made a vec", placed::<[u8; 16]>(), placed::<Vec<u8>>()),
        ("a string made bytes", placed::<String>(), placed::<Vec<u8>>()),
    ];
    let problems: Vec<String> =
        changes.into_iter().flat_map(|(what, before, after)| mismatches(what, before, after, false)).collect();
    assert_none("layout changes that keep a space's hash", &problems);
}

#[test]
fn a_type_renamed_or_changed_only_where_nothing_is_stored_hashes_the_same_everywhere() {
    let same = [
        ("the type renamed", placed::<base::Record>(), placed::<unstored::Contact>()),
        ("docs and visibility", placed::<base::Record>(), placed::<unstored::Record>()),
        ("an enum renamed", placed::<base::Kind>(), placed::<unstored::Category>()),
        ("the same type through a vec", placed::<Vec<base::Record>>(), placed::<Vec<unstored::Contact>>()),
    ];
    let problems: Vec<String> =
        same.into_iter().flat_map(|(what, before, after)| mismatches(what, before, after, true)).collect();
    assert_none("renames that change a space's hash", &problems);
}

#[test]
fn each_kind_hashes_its_kind_then_its_types_in_order() {
    type A = base::Record;
    type B = base::Kind;
    type C = u64;
    let (a, b, c) = (A::TYPE_HASH, B::TYPE_HASH, C::TYPE_HASH);
    assert_eq!(RkyvSpace::<A, B>::TYPE_HASHES, [a, b]);
    assert_eq!(StoreSpace::<A, B>::TYPE_HASHES, [a, b]);
    assert_eq!(AliasSpace::<A, B>::TYPE_HASHES, [a, b]);
    assert_eq!(SearchSpace::<A>::TYPE_HASHES, [a]);
    assert_eq!(LargeBlobSpace::<A>::TYPE_HASHES, [a]);
    assert_eq!(HeldBlobSpace::<A, B, C>::TYPE_HASHES, [a, b, c]);

    // The kinds' numbers are folded into every stored hash, so they never change
    let kinds = [
        (SpaceKind::Rkyv, 1),
        (SpaceKind::Store, 2),
        (SpaceKind::Alias, 3),
        (SpaceKind::Search, 4),
        (SpaceKind::LargeBlob, 5),
        (SpaceKind::HeldBlob, 6),
    ];
    for (kind, number) in kinds {
        assert_eq!(kind as u8, number, "{kind:?}");
    }
    let folded = |kind: SpaceKind, hashes: &[u128]| fold_hashes(kind as u128, hashes);
    assert_eq!(RkyvSpace::<A, B>::HASH, folded(SpaceKind::Rkyv, &[a, b]));
    assert_eq!(StoreSpace::<A, B>::HASH, folded(SpaceKind::Store, &[a, b]));
    assert_eq!(AliasSpace::<A, B>::HASH, folded(SpaceKind::Alias, &[a, b]));
    assert_eq!(SearchSpace::<A>::HASH, folded(SpaceKind::Search, &[a]));
    assert_eq!(LargeBlobSpace::<A>::HASH, folded(SpaceKind::LargeBlob, &[a]));
    assert_eq!(HeldBlobSpace::<A, B, C>::HASH, folded(SpaceKind::HeldBlob, &[a, b, c]));
}

#[test]
fn no_two_spaces_hash_alike_across_kinds_or_with_their_types_swapped() {
    type A = base::Record;
    type B = base::Kind;
    type C = u64;
    let hashes = [
        ("RkyvSpace<A, B>", RkyvSpace::<A, B>::HASH),
        ("RkyvSpace<B, A>", RkyvSpace::<B, A>::HASH),
        ("RkyvSpace<A, A>", RkyvSpace::<A, A>::HASH),
        ("StoreSpace<A, B>", StoreSpace::<A, B>::HASH),
        ("StoreSpace<B, A>", StoreSpace::<B, A>::HASH),
        ("AliasSpace<A, B>", AliasSpace::<A, B>::HASH),
        ("AliasSpace<B, A>", AliasSpace::<B, A>::HASH),
        ("SearchSpace<A>", SearchSpace::<A>::HASH),
        ("SearchSpace<B>", SearchSpace::<B>::HASH),
        ("LargeBlobSpace<A>", LargeBlobSpace::<A>::HASH),
        ("LargeBlobSpace<B>", LargeBlobSpace::<B>::HASH),
        ("HeldBlobSpace<A, B, C>", HeldBlobSpace::<A, B, C>::HASH),
        ("HeldBlobSpace<A, C, B>", HeldBlobSpace::<A, C, B>::HASH),
        ("HeldBlobSpace<B, A, C>", HeldBlobSpace::<B, A, C>::HASH),
        ("HeldBlobSpace<B, C, A>", HeldBlobSpace::<B, C, A>::HASH),
        ("HeldBlobSpace<C, A, B>", HeldBlobSpace::<C, A, B>::HASH),
        ("HeldBlobSpace<C, B, A>", HeldBlobSpace::<C, B, A>::HASH),
        ("the bare kind numbers", fold_hashes(1, &[])),
    ];
    let mut problems = Vec::new();
    for (index, (first, hash)) in hashes.iter().enumerate() {
        for (second, other) in &hashes[index + 1..] {
            if hash == other {
                problems.push(format!("`{first}` hashes like `{second}`"));
            }
        }
    }
    assert_none("spaces that hash alike", &problems);
}
