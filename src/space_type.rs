//! Space kinds and type hashes, which an open checks every space against.

use migrateable::fold_hashes;

/// Kind of a space
///
/// Each discriminant is part of every hash of its spaces, and never changes.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceKind {
    /// [`RkyvSpace`](crate::RkyvSpace)
    Rkyv = 1,
    /// [`StoreSpace`](crate::StoreSpace)
    Store = 2,
    /// [`AliasSpace`](crate::AliasSpace)
    Alias = 3,
    /// Search space
    Search = 4,
    /// [`LargeBlobSpace`](crate::LargeBlobSpace)
    LargeBlob = 5,
    /// [`HeldBlobSpace`](crate::HeldBlobSpace)
    HeldBlob = 6,
}

/// Space type, whose hash the database records and checks migrations against
pub trait SpaceType {
    /// Kind of the space
    const KIND: SpaceKind;
    /// `TYPE_HASH` of each type parameter, in order
    const TYPE_HASHES: &'static [u128];
    /// Fold of `KIND` and `TYPE_HASHES`
    const HASH: u128 = fold_hashes(Self::KIND as u128, Self::TYPE_HASHES);
}

/// A declared space's type and derivation, as they're recorded in the `space/` entry of the space and of each of its
/// parts
#[derive(Clone, Debug)]
pub(crate) struct Declared {
    pub(crate) hash: u128,
    pub(crate) type_name: String,
    /// The name of the derivation that rebuilds the space, and `None` unless it's derived
    pub(crate) derived_by: Option<String>,
}

impl Declared {
    /// A space of type `S`, which its group makes derived when it is
    pub(crate) fn of<S: SpaceType>() -> Self {
        Self {
            hash: S::HASH,
            type_name: short_type_name(std::any::type_name::<S>()),
            derived_by: None,
        }
    }
}

/// `type_name` without module paths, so `kerros::rkyv_space::RkyvSpace<app::NoteKeyV1, u32>` reads
/// `RkyvSpace<NoteKeyV1, u32>`
pub(crate) fn short_type_name(name: &str) -> String {
    let mut segments = name.split("::").peekable();
    let mut short = String::with_capacity(name.len());
    while let Some(segment) = segments.next() {
        match segments.peek() {
            Some(_) => short.push_str(segment.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')),
            None => short.push_str(segment),
        }
    }
    short
}

#[cfg(test)]
mod tests {
    use fjall::Slice;
    use migrateable::HashedTypeDef;

    use super::*;
    use crate::{AliasSpace, HeldBlobSpace, LargeBlobSpace, RkyvSpace, StoreSpace};

    /// The same key and value under other names, and each changed in what it stores
    #[allow(dead_code, reason = "they're only hashed")]
    mod note {
        use migrateable::HashedTypeDef;

        #[derive(HashedTypeDef)]
        pub(super) struct Key {
            pub(super) contact: u32,
        }

        #[derive(HashedTypeDef)]
        pub(super) struct Value {
            pub(super) text: String,
        }
    }

    #[allow(dead_code, reason = "they're only hashed")]
    mod renamed {
        use migrateable::HashedTypeDef;

        #[derive(HashedTypeDef)]
        pub(super) struct NoteKey {
            pub(super) contact: u32,
        }

        #[derive(HashedTypeDef)]
        pub(super) struct NoteValue {
            pub(super) text: String,
        }
    }

    #[allow(dead_code, reason = "they're only hashed")]
    mod changed {
        use migrateable::HashedTypeDef;

        #[derive(HashedTypeDef)]
        pub(super) struct Key {
            pub(super) contact: u64,
        }

        #[derive(HashedTypeDef)]
        pub(super) struct Value {
            pub(super) text: String,
            pub(super) edits: u32,
        }
    }

    #[test]
    fn type_names_leave_out_module_paths() {
        assert_eq!(short_type_name("a::b::Space<c::Key, [u8; 16], (d::E, u32)>"), "Space<Key, [u8; 16], (E, u32)>");
        assert_eq!(short_type_name("u32"), "u32");
        assert_eq!(Declared::of::<StoreSpace<u32, Slice>>().type_name, "StoreSpace<u32, Slice>");
    }

    #[test]
    fn a_space_hashes_its_kind_and_its_types_in_order() {
        let hashes = [
            RkyvSpace::<u32, u64>::HASH,
            RkyvSpace::<u64, u32>::HASH,
            AliasSpace::<u32, u64>::HASH,
            StoreSpace::<u32, u64>::HASH,
            StoreSpace::<u32, Slice>::HASH,
            LargeBlobSpace::<u32>::HASH,
            HeldBlobSpace::<u32, u32, u64>::HASH,
            HeldBlobSpace::<u32, u64, u32>::HASH,
        ];
        for (index, hash) in hashes.iter().enumerate() {
            assert!(!hashes[index + 1..].contains(hash), "{index} hashes like a later one");
        }
    }

    #[test]
    fn a_space_hash_follows_what_its_types_store_and_never_their_names() {
        type Notes<K, V> = RkyvSpace<K, V>;
        let original = Notes::<note::Key, note::Value>::HASH;
        assert_eq!(original, Notes::<renamed::NoteKey, renamed::NoteValue>::HASH, "renamed types");
        assert_ne!(original, Notes::<changed::Key, note::Value>::HASH, "a key field's type changed");
        assert_ne!(original, Notes::<note::Key, changed::Value>::HASH, "a value field added");
        assert_ne!(original, Notes::<note::Key, Option<note::Value>>::HASH, "the value wrapped");
        assert_eq!(StoreSpace::<u32, Slice>::HASH, StoreSpace::<u32, Vec<u8>>::HASH, "the same bytes stored");
        assert_eq!(note::Key::TYPE_HASH, renamed::NoteKey::TYPE_HASH);
        assert_eq!(
            HeldBlobSpace::<note::Key, u32, note::Value>::HASH,
            HeldBlobSpace::<renamed::NoteKey, u32, renamed::NoteValue>::HASH
        );
        assert_ne!(LargeBlobSpace::<note::Key>::HASH, LargeBlobSpace::<changed::Key>::HASH);
    }

    #[cfg(feature = "search")]
    #[test]
    fn a_search_space_hashes_its_key() {
        use crate::SearchSpace;

        assert_eq!(SearchSpace::<note::Key>::HASH, SearchSpace::<renamed::NoteKey>::HASH);
        assert_ne!(SearchSpace::<note::Key>::HASH, SearchSpace::<changed::Key>::HASH);
        assert_ne!(SearchSpace::<u32>::HASH, LargeBlobSpace::<u32>::HASH);
    }
}
