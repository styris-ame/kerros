//! Typed key prefixes and ranges: what each scan of a space reads, in what order, and what it never reaches

use std::borrow::Cow;
use std::fmt::Debug;
use std::ops::Bound::{Excluded, Included, Unbounded};

use anyhow::Result;
use kerros::prelude::*;
use kerros::{
    AliasSpace, Database, DatabaseConfig, Handle, IntoStored, Key, KeyPrefix, KeyRange, KeySource, KeyWriter, NoTx, OverseerKey,
    Prefix, RkyvSpace, Schema, Slice, SpaceGroup, SpaceKey, StoreSpace, ToKeySlice, encode_key,
};
use migrateable::HashedTypeDef;

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey, HashedTypeDef, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "overseer", derive(zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type))]
struct NoteKey {
    contact: u32,
    kind: String,
    at: u64,
}

fn note(contact: u32, kind: &str, at: u64) -> NoteKey {
    NoteKey {
        contact,
        kind: kind.to_owned(),
        at,
    }
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey, HashedTypeDef, Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "overseer", derive(zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type))]
struct Pair {
    a: u8,
    b: u8,
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct Named<'a>(Cow<'a, str>, u32);

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct Tagged<T> {
    tag: T,
    id: u32,
}

// Shapes whose prefix impls could overlap others or break the orphan rule, which this file compiling rules out. Each
// gets a bare first-field prefix unless that field is generic, a tuple or `()`.

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct Borrowing<'a, T> {
    name: Cow<'a, str>,
    tag: T,
    tags: Vec<(Cow<'a, str>, T)>,
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct Generic<T> {
    id: u32,
    tag: T,
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct Fixed<const N: usize> {
    id: [u8; N],
    n: u32,
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct Nested {
    pair: Pair,
    n: u8,
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct UnitFirst {
    unit: (),
    n: u8,
}

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
struct TupleFirst {
    pair: (u8, u8),
    n: u8,
}

macro_rules! key_struct {
    ($name:ident, $first:ty) => {
        #[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
        struct $name {
            first: $first,
            second: u8,
        }
    };
}

key_struct!(FromMacro, u16);

#[derive(storekey::Encode, storekey::BorrowDecode, kerros::SpaceKey)]
enum Kind {
    Note(u32),
    Group,
}

/// Newest first: stores the complement, so a larger value sorts earlier. Its `Encode` is hand-written, so it implements
/// `Key` and its whole-key prefix by hand rather than deriving prefixes that assume derived field encoding.
#[derive(HashedTypeDef, Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "overseer", derive(zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type))]
struct Descending(u64);

impl storekey::Encode for Descending {
    fn encode<W: std::io::Write>(&self, w: &mut storekey::Writer<W>) -> Result<(), storekey::EncodeError> {
        w.write_u64(!self.0)
    }
}

impl<'de> storekey::BorrowDecode<'de> for Descending {
    fn borrow_decode(r: &mut storekey::BorrowReader<'de>) -> Result<Self, storekey::DecodeError> {
        Ok(Self(!r.read_u64()?))
    }
}

impl Key for Descending {
    type Borrowed<'a> = Descending;
}

impl KeyPrefix<Descending> for Descending {
    fn write_prefix(&self, out: &mut Vec<u8>) {
        KeyWriter::new(out).encode(self);
    }

    fn is_whole_key(&self) -> bool {
        true
    }
}

/// A schema of the one group `test`
#[derive(Schema)]
struct Test<G> {
    test: G,
}

/// Opens a fresh store of the group `G`. The database comes first so it closes before its directory goes.
fn open<G>() -> Result<(Database<Test<G>>, tempfile::TempDir)>
where
    Test<G>: Schema,
{
    let dir = tempfile::tempdir()?;
    Ok((Database::open(DatabaseConfig::new(dir.path()))?, dir))
}

/// One space of `K` keys
#[derive(SpaceGroup)]
struct Keyed<K: KeySource<K> + HashedTypeDef + OverseerKey> {
    keys: StoreSpace<K, Slice>,
}

/// A fresh store of one space of `K` keys, `db.test.keys`
type Opened<K> = (Database<Test<Keyed<K>>>, tempfile::TempDir);

fn empty() -> Slice {
    Slice::from(Vec::new())
}

fn keys<K, E: Debug>(keys: impl Iterator<Item = Result<SpaceKey<K>, E>>) -> Vec<K>
where
    K: for<'a> KeySource<K, GetType<'a> = K>,
{
    keys.map(|key| key.unwrap().get()).collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// A `String`-keyed space holding `stored`
fn string_space(stored: &[&str]) -> Result<Opened<String>> {
    let (db, dir) = keyed::<String>()?;
    let mut tx = db.write_tx()?;
    for key in stored {
        db.test.keys.insert(&mut tx, *key, empty())?;
    }
    tx.commit()??;
    Ok((db, dir))
}

fn note_space(stored: &[NoteKey]) -> Result<Opened<NoteKey>> {
    let (db, dir) = keyed::<NoteKey>()?;
    let mut tx = db.write_tx()?;
    for key in stored {
        db.test.keys.insert(&mut tx, key, empty())?;
    }
    tx.commit()??;
    Ok((db, dir))
}

#[test]
fn string_keys_scan_by_starts_with_and_bound_by_whole_keys() -> Result<()> {
    let (db, _dir) = string_space(&["a", "ab", "abc", "abd", "b"])?;
    let space = &db.test.keys;

    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, "ab")), strings(&["ab", "abc", "abd"]));
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded("ab"), Unbounded))), strings(&["abc", "abd", "b"]));
    assert_eq!(keys(space.range_keys(&NoTx, "ab"..="abc")), strings(&["ab", "abc"]));
    assert_eq!(keys(space.range_keys(&NoTx, "ab".."abd")), strings(&["ab", "abc"]));
    assert_eq!(keys(space.range_keys(&NoTx, .."abc").rev()), strings(&["ab", "a"]));
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, Cow::Borrowed("abc"))), strings(&["abc"]));
    Ok(())
}

/// Stores `stored`, given in stored order, then pages through it every way: forward from the last key's value, and
/// backward from the last key as stored, a few keys at a time
fn assert_pages<K>(opened: Result<Opened<K>>, stored: &[K]) -> Result<()>
where
    K: KeyPrefix<K> + Clone + Debug + PartialEq + for<'a> KeySource<K, GetType<'a> = K> + HashedTypeDef + OverseerKey,
    for<'a> &'a K: ToKeySlice<K>,
{
    let (db, _dir) = opened?;
    let space = &db.test.keys;
    let mut tx = db.write_tx()?;
    for key in stored {
        space.insert(&mut tx, key, empty())?;
    }
    tx.commit()??;
    assert_eq!(keys(space.iter_keys(&NoTx)), stored);

    for size in 1..=3 {
        let mut forward = Vec::new();
        let mut last: Option<K> = None;
        loop {
            let start = last.as_ref().map_or(Unbounded, Excluded);
            let page = keys(space.range_keys(&NoTx, (start, Unbounded)).take(size));
            let Some(next) = page.last().cloned() else {
                break;
            };
            forward.extend(page);
            last = Some(next);
        }
        assert_eq!(forward, stored, "forward, {size} at a time");

        let mut backward = Vec::new();
        let mut last: Option<SpaceKey<K>> = None;
        loop {
            let end = last.as_ref().map_or(Unbounded, Excluded);
            let page: Vec<SpaceKey<K>> = space.range_keys(&NoTx, (Unbounded, end)).rev().take(size).collect::<Result<_>>()?;
            let Some(next) = page.last().cloned() else {
                break;
            };
            backward.extend(page.iter().map(SpaceKey::get));
            last = Some(next);
        }
        backward.reverse();
        assert_eq!(backward, stored, "backward, {size} at a time");
    }
    Ok(())
}

/// A space of `K` keys
fn keyed<K: KeySource<K> + HashedTypeDef + OverseerKey>() -> Result<Opened<K>> {
    open::<Keyed<K>>()
}

#[test]
fn paging_with_the_last_key_shown_skips_and_repeats_nothing() -> Result<()> {
    let raw = ["a", "ab", "ab\0", "ab\0\0", "ab\u{1}", "abc", "b", "ba", "\u{ff}"];
    assert_pages(keyed(), &strings(&raw))?;
    assert_pages(keyed(), &[0u32, 1, 255, 256, u32::MAX])?;
    assert_pages(keyed(), &[i64::MIN, -256, -1, 0, 1, i64::MAX])?;
    assert_pages(keyed(), &[false, true])?;
    let tuples = [(1u32, ""), (1, "\0"), (1, "a"), (1, "a\0"), (2, ""), (u32::MAX, "\u{ff}")];
    assert_pages(keyed(), &tuples.map(|(number, text)| (number, text.to_owned())))?;
    assert_pages(keyed(), &[note(1, "", 0), note(1, "", u64::MAX), note(1, "\0", 0), note(1, "a", 0), note(2, "", 0)])?;
    assert_pages(
        keyed(),
        &[
            Pair {
                a: 0,
                b: 0,
            },
            Pair {
                a: 0,
                b: 255,
            },
            Pair {
                a: 255,
                b: 0,
            },
            Pair {
                a: 255,
                b: 255,
            },
        ],
    )?;
    assert_pages(keyed(), &[Descending(u64::MAX), Descending(9), Descending(0)])?;
    Ok(())
}

#[test]
fn an_excluded_whole_key_starts_at_the_next_possible_key() -> Result<()> {
    let (db, _dir) = keyed::<u32>()?;
    let space = &db.test.keys;
    let mut tx = db.write_tx()?;
    for number in [0, 1, 2, u32::MAX] {
        space.insert(&mut tx, number, empty())?;
    }
    tx.commit()??;

    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(1u32), Unbounded))), [2, u32::MAX]);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(u32::MAX), Unbounded))), Vec::<u32>::new());
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(0u32), Excluded(2u32)))), [1]);
    Ok(())
}

#[test]
fn leading_fields_scan_whole_fields_only() -> Result<()> {
    let (db, _dir) = note_space(&[note(1, "ke", 1), note(1, "ke", 2), note(1, "kefir", 1), note(2, "ke", 1)])?;
    let space = &db.test.keys;

    let ke = [note(1, "ke", 1), note(1, "ke", 2)];
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, (1u32, "ke"))), ke);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, (&1u32, &"ke".to_owned()))), ke);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, (1u32, Cow::Borrowed("ke")))), ke);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, 1u32)), [note(1, "ke", 1), note(1, "ke", 2), note(1, "kefir", 1)]);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, (1u32,))), keys(space.iter_keys_prefixed(&NoTx, 1u32)));
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, note(1, "ke", 2))), [note(1, "ke", 2)]);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, 1u32).rev()).first(), Some(&note(1, "kefir", 1)));
    Ok(())
}

#[test]
fn leading_field_bounds_cover_every_key_under_them() -> Result<()> {
    let stored = [note(1, "ke", 1), note(1, "ke", 2), note(1, "kefir", 1), note(2, "a", 1), note(3, "a", 1)];
    let (db, _dir) = note_space(&stored)?;
    let space = &db.test.keys;

    assert_eq!(keys(space.range_keys(&NoTx, (Excluded((1u32,)), Unbounded))), stored[3..]);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(1u32), Unbounded))), stored[3..]);
    assert_eq!(keys(space.range_keys(&NoTx, ..=(2u32,))), stored[..4]);
    assert_eq!(keys(space.range_keys(&NoTx, ..(2u32,))), stored[..3]);
    assert_eq!(keys(space.range_keys(&NoTx, (2u32,)..)), stored[3..]);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded((1u32, "ke")), Unbounded))), stored[2..]);
    assert_eq!(keys(space.range_keys(&NoTx, (1u32, "ke")..=(1u32, "ke"))), stored[..2]);

    let first_contact = Prefix::<NoteKey>::new(1u32);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(&first_contact), Unbounded))), stored[3..]);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, &first_contact)), stored[..3]);
    Ok(())
}

#[test]
fn leading_fields_with_no_successor_end_a_range() -> Result<()> {
    let stored = [
        Pair {
            a: 0,
            b: 0,
        },
        Pair {
            a: 255,
            b: 0,
        },
        Pair {
            a: 255,
            b: 255,
        },
    ];
    let (db, _dir) = keyed::<Pair>()?;
    let space = &db.test.keys;
    let mut tx = db.write_tx()?;
    for key in stored {
        space.insert(&mut tx, key, empty())?;
    }
    tx.commit()??;

    assert_eq!(keys(space.range_keys(&NoTx, (Excluded((255u8,)), Unbounded))), Vec::<Pair>::new());
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(255u8), Unbounded))), Vec::<Pair>::new());
    assert_eq!(keys(space.range_keys(&NoTx, ..=(255u8,))), stored);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(stored[2]), Unbounded))), Vec::<Pair>::new());
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(stored[0]), Included(stored[2])))), stored[1..]);
    Ok(())
}

#[test]
fn the_empty_prefix_covers_every_key() -> Result<()> {
    let (db, _dir) = string_space(&["\0", "a", "\u{ff}"])?;
    let space = &db.test.keys;
    let all = strings(&["\0", "a", "\u{ff}"]);

    // The empty string is a whole key that sorts before every stored one
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(""), Unbounded))), all);
    assert_eq!(keys(space.range_keys(&NoTx, ..="")), Vec::<String>::new());
    assert_eq!(keys(space.range_keys(&NoTx, ""..)), all);

    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(()), Unbounded))), Vec::<String>::new());
    assert_eq!(keys(space.range_keys(&NoTx, ..=())), all);
    assert_eq!(keys(space.range_keys(&NoTx, ..)), all);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, ())), all);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, Prefix::all())), all);
    Ok(())
}

#[test]
fn a_range_whose_start_is_past_its_end_is_empty() -> Result<()> {
    let (db, _dir) = string_space(&["a", "b"])?;
    let space = &db.test.keys;
    let none = Vec::<String>::new();

    assert_eq!(keys(space.range_keys(&NoTx, "b".."a")), none);
    assert_eq!(keys(space.range_keys(&NoTx, "b"..="a")), none);
    assert_eq!(keys(space.range_keys(&NoTx, "a".."a")), none);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded("a"), Excluded("a")))), none);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded("a"), Included("a")))), none);
    assert_eq!(keys(space.range_keys(&NoTx, "a"..="a")), strings(&["a"]));

    let (db, _dir) = note_space(&[note(1, "a", 1), note(2, "a", 1)])?;
    let range = KeyRange::from((Excluded((1u32,)), Included((1u32,))));
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, range.clone())), Vec::<NoteKey>::new());
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, (2u32,)..(1u32,))), Vec::<NoteKey>::new());
    Ok(())
}

#[test]
fn integer_literals_infer_in_bare_and_tuple_prefixes() -> Result<()> {
    let (db, _dir) = keyed::<i32>()?;
    let mut tx = db.write_tx()?;
    for number in [-2, -1, 0, 1, 2] {
        db.test.keys.insert(&mut tx, number, empty())?;
    }
    tx.commit()??;
    assert_eq!(keys(db.test.keys.iter_keys_prefixed(&NoTx, -1)), [-1]);
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, -1..1)), [-1, 0]);
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, (Excluded(0), Unbounded))), [1, 2]);
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, ..=-2)), [-2]);

    let (db, _dir) = keyed::<(u32, String)>()?;
    let mut tx = db.write_tx()?;
    for key in [(1, "a"), (1, "b"), (2, "a")] {
        db.test.keys.insert(&mut tx, (key.0, key.1.to_owned()), empty())?;
    }
    tx.commit()??;
    assert_eq!(keys(db.test.keys.iter_keys_prefixed(&NoTx, (1,))).len(), 2);
    assert_eq!(keys(db.test.keys.iter_keys_prefixed(&NoTx, (1, "b"))), [(1, "b".to_owned())]);
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, (Excluded((1,)), Unbounded))), [(2, "a".to_owned())]);

    let (db, _dir) = note_space(&[note(1, "a", 1), note(2, "a", 1)])?;
    assert_eq!(keys(db.test.keys.iter_keys_prefixed(&NoTx, (2,))), [note(2, "a", 1)]);
    assert_eq!(keys(db.test.keys.iter_keys_prefixed(&NoTx, 2)), [note(2, "a", 1)]);
    assert_eq!(keys(db.test.keys.range_keys(&NoTx, (2,)..)), [note(2, "a", 1)]);
    Ok(())
}

#[test]
fn a_hand_written_key_orders_and_bounds_by_its_own_encoding() -> Result<()> {
    let (db, _dir) = keyed::<Descending>()?;
    let space = &db.test.keys;
    let mut tx = db.write_tx()?;
    for value in [1, 5, 9] {
        space.insert(&mut tx, Descending(value), empty())?;
    }
    tx.commit()??;

    assert_eq!(keys(space.iter_keys(&NoTx)), [Descending(9), Descending(5), Descending(1)]);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(Descending(9)), Unbounded))), [Descending(5), Descending(1)]);
    assert_eq!(keys(space.range_keys(&NoTx, ..=Descending(5))), [Descending(9), Descending(5)]);
    Ok(())
}

#[test]
fn derived_prefixes_are_byte_prefixes_of_their_key() {
    fn prefixes<K: Key>(key: &K) -> Vec<Vec<u8>> {
        let mut prefixes = Vec::new();
        key.leading_prefixes(|prefix| prefixes.push(prefix.to_vec()));
        prefixes
    }

    fn check<K: Key + storekey::Encode>(key: &K, expected: usize) {
        let encoded = encode_key(key);
        let prefixes = prefixes(key);
        assert_eq!(prefixes.len(), expected);
        assert!(prefixes.iter().all(|prefix| encoded.starts_with(prefix)));
        assert_eq!(prefixes.last(), Some(&encoded));
    }

    // two leading tuples, the bare first field and the whole key
    check(&note(7, "kind", 9), 4);
    check(
        &Pair {
            a: 1,
            b: 0,
        },
        3,
    );
    // a first field that's generic or borrows gets no bare prefix
    check(&Named(Cow::Borrowed("name"), 3), 2);
    check(
        &Tagged {
            tag: "x".to_owned(),
            id: 1,
        },
        2,
    );
    check(&Kind::Note(3), 1);
    check(&Kind::Group, 1);
    check(
        &Borrowing {
            name: Cow::Borrowed("name"),
            tag: 1u8,
            tags: vec![(Cow::Borrowed("a"), 2)],
        },
        3,
    );
    check(
        &Generic {
            id: 1,
            tag: 2u8,
        },
        3,
    );
    check(
        &Fixed {
            id: [0, 1, 2],
            n: 3,
        },
        2,
    );
    check(
        &Nested {
            pair: Pair {
                a: 1,
                b: 2,
            },
            n: 3,
        },
        3,
    );
    check(
        &UnitFirst {
            unit: (),
            n: 1,
        },
        2,
    );
    check(
        &TupleFirst {
            pair: (1, 2),
            n: 3,
        },
        2,
    );
    check(
        &FromMacro {
            first: 1,
            second: 2,
        },
        3,
    );
    assert_eq!(Prefix::<Generic<u8>>::new(1), Prefix::new((1,)));
    assert_eq!(Prefix::<FromMacro>::new(1), Prefix::new((1,)));
    assert_eq!(
        Prefix::<Nested>::new(Pair {
            a: 1,
            b: 2
        }),
        Prefix::new((Pair {
            a: 1,
            b: 2
        },))
    );

    let prefix = Prefix::<Named>::new(("name",));
    assert_eq!(prefix, Prefix::new((Cow::Borrowed("name"),)));
    assert_eq!(prefixes(&Named(Cow::Borrowed("name"), 3))[0], encode_key("name"));
    assert_eq!(encode_key(&note(1, "a", 2)), storekey::encode_vec(&note(1, "a", 2)).unwrap());
}

#[test]
fn prefix_probes_read_and_remove_under_a_prefix() -> Result<()> {
    let (db, _dir) = note_space(&[note(1, "a", 1), note(1, "b", 1), note(2, "a", 1)])?;
    let space = &db.test.keys;

    assert_eq!(space.first_prefixed(&NoTx, 1u32)?.map(|(key, _)| key.get()), Some(note(1, "a", 1)));
    assert!(space.first_prefixed(&NoTx, 3u32)?.is_none());
    assert!(space.contains_prefixed(&NoTx, (2u32, "a"))?);
    assert!(!space.contains_prefixed(&NoTx, (2u32, "b"))?);

    let mut tx = db.write_tx()?;
    assert_eq!(space.remove_prefixed(&mut tx, 1u32)?, 2);
    assert_eq!(keys(space.iter_keys(&tx)), [note(2, "a", 1)]);
    tx.commit()??;
    assert_eq!(keys(space.iter_keys(&NoTx)), [note(2, "a", 1)]);

    // A transaction's own writes under the prefix go too
    let mut tx = db.write_tx()?;
    space.insert(&mut tx, note(2, "b", 1), empty())?;
    assert_eq!(space.remove_prefixed(&mut tx, 2u32)?, 2);
    tx.commit()??;
    assert!(space.iter_keys(&NoTx).next().is_none());
    Ok(())
}

#[test]
fn remove_prefixed_conflicts_with_a_write_under_its_prefix_like_a_scan() -> Result<()> {
    let (db, _dir) = note_space(&[note(1, "a", 1), note(2, "a", 1)])?;
    let space = &db.test.keys;

    // A key added under the prefix that the removal never saw still conflicts with it
    let mut removing = db.write_tx()?;
    assert_eq!(space.remove_prefixed(&mut removing, 1u32)?, 1);
    let mut inserting = db.write_tx()?;
    space.insert(&mut inserting, note(1, "b", 1), empty())?;
    inserting.commit()??;
    assert!(removing.commit()?.is_err());

    // A write outside the prefix doesn't
    let mut removing = db.write_tx()?;
    assert_eq!(space.remove_prefixed(&mut removing, 2u32)?, 1);
    let mut inserting = db.write_tx()?;
    space.insert(&mut inserting, note(3, "a", 1), empty())?;
    inserting.commit()??;
    removing.commit()??;
    assert_eq!(keys(space.iter_keys(&NoTx)), [note(1, "a", 1), note(1, "b", 1), note(3, "a", 1)]);
    Ok(())
}

/// Fills a space keyed by `u32` with 1 to 5, each value made from its key by `value`, then runs the same scans over it
/// whatever its kind
fn check_number_space<S, R>(db: &Handle, space: &S, value: impl Fn(u32) -> R) -> Result<()>
where
    S: WriteSpace<Key = u32>,
    R: IntoStored<S::Codec>,
{
    let mut tx = db.write_tx()?;
    for number in 1..=5 {
        space.insert(&mut tx, number, value(number))?;
    }
    tx.commit()??;

    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, 3)), [3]);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, 3).rev()), [3]);
    assert_eq!(keys(space.range_keys(&NoTx, 2..4)), [2, 3]);
    assert_eq!(keys(space.range_keys(&NoTx, 2..=4).rev()), [4, 3, 2]);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(4), Unbounded))), [5]);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(u32::MAX), Unbounded))), Vec::<u32>::new());
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(()), Unbounded))), Vec::<u32>::new());
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(Prefix::all()), Unbounded))), Vec::<u32>::new());
    assert_eq!(keys(space.range_keys(&NoTx, ..=())).len(), 5);
    assert_eq!(space.range_values(&NoTx, ..).count(), 5);
    assert_eq!(space.range(&NoTx, 5..).count(), 1);
    assert!(space.first_prefixed(&NoTx, 4)?.is_some());
    assert!(space.contains_prefixed(&NoTx, 5)?);
    assert!(!space.contains_prefixed(&NoTx, 6)?);

    // Each page starts just after the last key the one before returned
    let mut paged = Vec::new();
    let mut page = space.range_keys(&NoTx, ..).take(2).collect::<Result<Vec<_>>>()?;
    while let Some(last) = page.last().cloned() {
        paged.extend(page.iter().map(SpaceKey::get));
        page = space.range_keys(&NoTx, (Excluded(&last), Unbounded)).take(2).collect::<Result<Vec<_>>>()?;
    }
    assert_eq!(paged, [1, 2, 3, 4, 5]);
    let mut paged = Vec::new();
    let mut page = space.range_keys(&NoTx, ..).rev().take(2).collect::<Result<Vec<_>>>()?;
    while let Some(last) = page.last().cloned() {
        paged.extend(page.iter().map(SpaceKey::get));
        page = space.range_keys(&NoTx, (Unbounded, Excluded(&last))).rev().take(2).collect::<Result<Vec<_>>>()?;
    }
    assert_eq!(paged, [5, 4, 3, 2, 1]);

    let mut tx = db.write_tx()?;
    assert_eq!(space.remove_prefixed(&mut tx, 2)?, 1);
    assert_eq!(space.remove_prefixed(&mut tx, ())?, 4);
    tx.commit()??;
    assert!(space.iter_keys(&NoTx).next().is_none());
    Ok(())
}

/// A space of each kind keyed by `u32`
#[derive(SpaceGroup)]
struct Kinds {
    store: StoreSpace<u32, Slice>,
    rkyv: RkyvSpace<u32, u32>,
    alias: AliasSpace<u32, u32>,
}

#[test]
fn every_space_kind_scans_by_typed_prefixes_and_ranges() -> Result<()> {
    let (db, _dir) = open::<Kinds>()?;
    let (handle, kinds) = (db.handle(), &db.test);
    check_number_space(&handle, &kinds.store, |_| empty())?;
    check_number_space(&handle, &kinds.rkyv, |number| number)?;
    check_number_space(&handle, &kinds.alias, |number| number)
}

/// `pairs` between two spaces, which sit right before and after it in `shared`
#[derive(SpaceGroup)]
struct Between {
    before: StoreSpace<u32, Slice>,
    pairs: StoreSpace<Pair, Slice>,
    after: StoreSpace<u32, Slice>,
}

#[test]
fn reads_stay_within_their_space() -> Result<()> {
    let (db, _dir) = open::<Between>()?;
    let Between {
        before,
        pairs: space,
        after,
    } = &db.test;
    let stored = [
        Pair {
            a: 0,
            b: 0,
        },
        Pair {
            a: 255,
            b: 255,
        },
    ];
    let mut tx = db.write_tx()?;
    for key in stored {
        space.insert(&mut tx, key, empty())?;
    }
    // Rows right against this space's own: the last key of the space before it, and the first of the one after
    before.insert(&mut tx, u32::MAX, empty())?;
    after.insert(&mut tx, 0, empty())?;
    tx.commit()??;

    assert_eq!(keys(space.range_keys(&NoTx, ..)), stored);
    assert_eq!(keys(space.range_keys(&NoTx, ..=(255u8,))), stored);
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded((255u8,)), Unbounded))), Vec::<Pair>::new());
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded((0u8,)), Unbounded))), stored[1..]);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, ())), stored);
    assert_eq!(keys(space.iter_keys_prefixed(&NoTx, 255u8)), stored[1..]);

    let last = space.range_keys(&NoTx, ..).next_back().unwrap()?;
    assert_eq!(keys(space.range_keys(&NoTx, (Excluded(&last), Unbounded))), Vec::<Pair>::new());

    // The whole-space reads too, so another space's row can't be read as this one's
    assert_eq!(keys(space.iter_keys(&NoTx)), stored);
    assert_eq!(space.iter(&NoTx).count(), 2);
    assert_eq!(space.len(&NoTx)?, 2);
    assert_eq!(space.first_key_value(&NoTx).unwrap().key()?.get(), stored[0]);
    assert_eq!(space.last_key_value(&NoTx).unwrap().key()?.get(), stored[1]);

    let mut tx = db.write_tx()?;
    space.remove_prefixed(&mut tx, ())?;
    tx.commit()??;
    assert!(space.is_empty(&NoTx)?);
    assert!(space.first_key_value(&NoTx).is_none());
    assert_eq!((before.len(&NoTx)?, after.len(&NoTx)?), (1, 1));
    Ok(())
}

#[cfg(feature = "overseer")]
#[test]
fn overseer_covers_the_crate_key_types() {
    fn covered<K: kerros::OverseerKey>() {}

    covered::<u8>();
    covered::<u16>();
    covered::<u32>();
    covered::<u64>();
    covered::<i8>();
    covered::<i16>();
    covered::<i32>();
    covered::<i64>();
    covered::<bool>();
    covered::<()>();
    covered::<(u32, String)>();
    covered::<(u8, u16, u32, u64, i8, bool)>();
}
