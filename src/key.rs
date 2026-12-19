//! Storekey-encoded key types.

use crate::prefix::{EncodesLike, KeyPrefix, KeyWriter};

/// Storekey-encoded key type
///
/// Implemented by `#[derive(SpaceKey)]`, and for the integers, `bool`, `()` and tuples of up to six key types.
pub trait Key {
    /// Type a stored key decodes to, the key itself or a form borrowing the stored bytes
    type Borrowed<'a>: storekey::BorrowDecode<'a> + storekey::Encode + Key;

    /// Hands `f` the encoding of every prefix `#[derive(SpaceKey)]` generates for this key's value, so a test can
    /// check each one is a byte prefix of the key
    #[doc(hidden)]
    fn leading_prefixes(&self, _f: impl FnMut(&[u8])) {}
}

macro_rules! owned_keys {
    ($($ty:ty),+) => {$(
        impl Key for $ty {
            type Borrowed<'a> = $ty;
        }

        impl KeyPrefix<$ty> for $ty {
            fn write_prefix(&self, out: &mut Vec<u8>) {
                KeyWriter::new(out).encode(self);
            }

            fn is_whole_key(&self) -> bool {
                true
            }
        }
    )+};
}

owned_keys!(u8, u16, u32, u64, u128, i8, i16, i32, i64, i128, bool);

/// Key of a space holding at most one row
impl Key for () {
    type Borrowed<'a> = ();
}

/// Its fields `$i`, each written from a `$P` standing in for the key's `$F`
macro_rules! tuple_prefix {
    ($whole:literal; ($($T:ident),+); $(($i:tt $P:ident $F:ident))+) => {
        impl<$($T,)+ $($P: EncodesLike<$F>),+> KeyPrefix<($($T,)+)> for ($($P,)+) {
            fn write_prefix(&self, out: &mut Vec<u8>) {
                let mut writer = KeyWriter::new(out);
                $(self.$i.encode_like(&mut writer);)+
            }

            fn is_whole_key(&self) -> bool {
                $whole
            }
        }
    };
}

/// Every proper leading tuple of the key `($T, …)`, taking one more field each time
macro_rules! leading_tuples {
    (($($T:ident),+) [$($taken:tt)*]; ($i:tt $P:ident $F:ident) $($rest:tt)+) => {
        tuple_prefix!(false; ($($T),+); $($taken)* ($i $P $F));
        leading_tuples!(($($T),+) [$($taken)* ($i $P $F)]; $($rest)+);
    };
    (($($T:ident),+) [$($taken:tt)*]; ($i:tt $P:ident $F:ident)) => {};
}

macro_rules! tuple_key {
    ($(($i:tt $P:ident $T:ident))+) => {
        impl<$($T),+> Key for ($($T,)+)
        where
            Self: storekey::Encode + for<'a> storekey::BorrowDecode<'a>,
        {
            type Borrowed<'a> = Self;
        }

        tuple_prefix!(true; ($($T),+); $(($i $P $T))+);
        leading_tuples!(($($T),+) []; $(($i $P $T))+);
    };
}

tuple_key!((0 P0 A));
tuple_key!((0 P0 A) (1 P1 B));
tuple_key!((0 P0 A) (1 P1 B) (2 P2 C));
tuple_key!((0 P0 A) (1 P1 B) (2 P2 C) (3 P3 D));
tuple_key!((0 P0 A) (1 P1 B) (2 P2 C) (3 P3 D) (4 P4 E));
tuple_key!((0 P0 A) (1 P1 B) (2 P2 C) (3 P3 D) (4 P4 E) (5 P5 F));
