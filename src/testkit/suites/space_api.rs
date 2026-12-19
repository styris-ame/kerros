//! Every space kind's reads and writes: scans from either end, the update family, and values that don't decode

use anyhow::{Result, anyhow};
use easy_rkyv::{Rkyv, TrustedRkyv, TrustedRkyvImpl, TrustedRkyvRef};
use kerros::prelude::*;
use kerros::{
    AliasSpace, Database, DatabaseConfig, Handle, IntoStored, NoTx, OptimisticWriteTx, ReturnType, RkyvCodec, RkyvSpace, Schema,
    Slice, SpaceGroup, SpaceKey, StoreSpace,
};
use tempfile::TempDir;

/// A schema of the one group `test`
#[derive(Schema)]
struct Test<G> {
    test: G,
}

/// Opens a fresh store of the group `G`. The database comes first so it closes before its directory goes.
fn open<G>() -> Result<(Database<Test<G>>, TempDir)>
where
    Test<G>: Schema,
{
    let dir = tempfile::tempdir()?;
    Ok((Database::open(DatabaseConfig::new(dir.path()))?, dir))
}

#[derive(SpaceGroup)]
struct Numbers {
    numbers: StoreSpace<u32, Slice>,
}

/// A space of each kind keyed by `u32`, whose values hold numbers
#[derive(SpaceGroup)]
struct Kinds {
    store: StoreSpace<u32, Slice>,
    rkyv: RkyvSpace<u32, u32>,
    alias: AliasSpace<u32, u32>,
}

fn numbers(keys: impl Iterator<Item = Result<SpaceKey<u32>>>) -> Vec<u32> {
    keys.map(|key| key.unwrap().get()).collect()
}

fn bytes(number: u32) -> Slice {
    Slice::from(&number.to_be_bytes()[..])
}

fn number(bytes: &Slice) -> u32 {
    u32::from_be_bytes(bytes[..].try_into().unwrap())
}

fn refused<R>() -> Result<Option<R>> {
    Err(anyhow!("refused"))
}

#[test]
fn rev_reads_every_scan_from_its_end() -> Result<()> {
    let (db, _dir) = open::<Numbers>()?;
    let space = &db.test.numbers;
    let mut tx = db.write_tx()?;
    for key in 1..=9 {
        space.insert(&mut tx, key, bytes(key))?;
    }
    tx.commit()??;

    assert_eq!(numbers(space.iter_keys(&NoTx).rev()), [9, 8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(numbers(space.iter_keys(&NoTx).rev().take(2)), [9, 8]);
    assert_eq!(numbers(space.range_keys(&NoTx, 3..7).rev()), [6, 5, 4, 3]);
    assert_eq!(numbers(space.iter_keys_prefixed(&NoTx, 4).rev()), [4]);
    assert_eq!(number(&space.iter(&NoTx).next_back().unwrap()?.1), 9);
    assert_eq!(number(&space.iter_values(&NoTx).next_back().unwrap()?), 9);
    assert_eq!(space.iter_guarded(&NoTx).next_back().unwrap().key()?.get(), 9);
    assert_eq!(space.last_key_value(&NoTx).unwrap().key()?.get(), 9);

    // Both ends of one scan meet in the middle, reading each row once
    let mut scan = space.range_keys(&NoTx, 2..=8);
    let ends = [scan.next(), scan.next_back(), scan.next(), scan.next_back()].map(|key| key.unwrap().unwrap().get());
    assert_eq!(ends, [2, 8, 3, 7]);
    assert_eq!(numbers(scan), [4, 5, 6]);
    Ok(())
}

/// Runs the whole update family on a space keyed by `u32` whose values hold numbers: `to` makes a value, `of` reads one
/// back, and `of_ref` reads one an update's closure is given
fn check_updates<S, R>(
    handle: &Handle,
    space: &S,
    to: impl Fn(u32) -> R,
    of: impl Fn(S::Value) -> u32,
    of_ref: impl for<'a> Fn(S::ValueRef<'a>) -> u32,
) -> Result<()>
where
    S: WriteSpace<Key = u32>,
    R: IntoStored<S::Codec>,
{
    use ReturnType::{NewValue, OldValue};

    let mut tx = handle.write_tx()?;
    let next = |old: S::ValueRef<'_>| Some(to(of_ref(old) + 1));

    // A missing row stays missing
    assert!(space.update(&mut tx, 1, Some(to(1)), NewValue)?.is_none());
    assert!(space.update_with(&mut tx, 1, next, NewValue)?.is_none());
    assert!(!space.contains_key(&tx, 1)?);

    space.insert(&mut tx, 1, to(10))?;
    assert_eq!(space.update(&mut tx, 1, Some(to(11)), OldValue)?.map(&of), Some(10));
    assert_eq!(space.update(&mut tx, 1, Some(to(12)), NewValue)?.map(&of), Some(12));
    assert_eq!(space.update_with(&mut tx, 1, next, NewValue)?.map(&of), Some(13));
    assert_eq!(space.try_update_with(&mut tx, 1, |old| Ok(next(old)), OldValue)?.map(&of), Some(13));
    let error = space.try_update_with(&mut tx, 1, |_| refused::<R>(), NewValue).err().map(|error| error.to_string());
    assert_eq!(error.as_deref(), Some("refused"));
    assert_eq!(space.get(&tx, 1)?.map(&of), Some(14));
    assert!(space.size_of(&tx, 1)?.is_some());
    assert!(space.size_of(&tx, 99)?.is_none());
    assert_eq!(space.update(&mut tx, 1, None::<R>, OldValue)?.map(&of), Some(14));
    assert!(!space.contains_key(&tx, 1)?);

    // Missing rows are inserted, and existing ones updated
    assert_eq!(space.update_or_insert(&mut tx, 2, next, Some(to(20)), NewValue)?.map(&of), Some(20));
    assert_eq!(space.update_or_insert(&mut tx, 2, next, Some(to(20)), NewValue)?.map(&of), Some(21));
    assert_eq!(space.update_or_insert_with(&mut tx, 3, next, || Some(to(30)), OldValue)?.map(&of), None);
    assert_eq!(space.update_or_insert_with(&mut tx, 3, next, || Some(to(30)), OldValue)?.map(&of), Some(30));
    assert_eq!(space.get(&tx, 3)?.map(&of), Some(31));
    assert_eq!(space.try_update_or_insert(&mut tx, 4, |_| refused::<R>(), Some(to(40)), NewValue)?.map(&of), Some(40));
    assert!(space.try_update_or_insert(&mut tx, 4, |_| refused::<R>(), Some(to(40)), NewValue).is_err());
    assert_eq!(space.get(&tx, 4)?.map(&of), Some(40));
    assert!(space.try_update_or_insert_with(&mut tx, 5, |old| Ok(next(old)), refused::<R>, NewValue).is_err());
    assert!(!space.contains_key(&tx, 5)?);
    let inserted = space.try_update_or_insert_with(&mut tx, 5, |old| Ok(next(old)), || Ok(Some(to(50))), NewValue)?;
    assert_eq!(inserted.map(&of), Some(50));

    // Fetching updates see the value or `None`, and return the new or the old value
    let count = |old: Option<S::ValueRef<'_>>| Some(to(old.map_or(0, &of_ref) + 1));
    assert_eq!(space.update_fetch(&mut tx, 6, count)?.map(&of), Some(1));
    assert_eq!(space.update_fetch(&mut tx, 6, count)?.map(&of), Some(2));
    assert_eq!(space.fetch_update(&mut tx, 6, count)?.map(&of), Some(2));
    assert_eq!(space.get(&tx, 6)?.map(&of), Some(3));
    assert_eq!(space.fetch_update(&mut tx, 6, |_| None::<R>)?.map(&of), Some(3));
    assert!(!space.contains_key(&tx, 6)?);

    let made = |old: Option<S::ValueRef<'_>>| Ok(Some(to(old.map_or(70, |old| of_ref(old) + 1))));
    assert_eq!(space.try_update_fetch(&mut tx, 7, made)?.map(&of), Some(70));
    assert_eq!(space.try_fetch_update(&mut tx, 7, made)?.map(&of), Some(70));
    assert!(space.try_update_fetch(&mut tx, 7, |_| refused::<R>()).is_err());
    assert_eq!(space.try_fetch_update(&mut tx, 7, |_| Ok(None::<R>))?.map(&of), Some(71));
    assert!(!space.contains_key(&tx, 7)?);

    assert_eq!(space.take(&mut tx, 5)?.map(&of), Some(50));
    assert!(space.take(&mut tx, 5)?.is_none());
    space.remove(&mut tx, 4);
    tx.commit()??;

    assert_eq!(numbers(space.iter_keys(&NoTx)), [2, 3]);
    assert_eq!(space.iter_values(&NoTx).map(|value| of(value.unwrap())).collect::<Vec<_>>(), [21, 31]);
    assert_eq!(space.len(&NoTx)?, 2);
    Ok(())
}

#[test]
fn every_space_kind_runs_the_whole_update_family() -> Result<()> {
    let (db, _dir) = open::<Kinds>()?;
    let (handle, kinds) = (db.handle(), &db.test);
    check_updates(&handle, &kinds.store, bytes, |value| number(&value), |value| number(&value))?;
    check_updates(&handle, &kinds.rkyv, |number| number, |value| value.to_native(), |value| value.to_native())?;
    check_updates(&handle, &kinds.alias, |number| number, |value| value.get(), |value| value.get())
}

/// Stores a `u32` in each form an rkyv space takes it in: the value, a reference, and its archive borrowed, or held in
/// a `Slice`, a `Vec` or `Bytes`
fn check_rkyv_inputs<S>(handle: &Handle, space: &S) -> Result<()>
where
    S: WriteSpace<Key = u32, Value = TrustedRkyv<u32>, Codec = RkyvCodec<u32>>,
{
    let archive = |number: u32| Rkyv::serialize(&number).unwrap().to_vec();
    let mut tx = handle.write_tx()?;
    space.insert(&mut tx, 1, 1u32)?;
    let reference = &2u32;
    space.insert(&mut tx, 2, reference)?;
    let first = space.get(&tx, 1)?.unwrap();
    space.insert(&mut tx, 3, first)?;
    space.insert(&mut tx, 4, TrustedRkyvRef::<u32>::new(&archive(4)))?;
    space.insert(&mut tx, 5, TrustedRkyvRef::<u32>::new(&archive(5)).to_owned())?;
    space.insert(&mut tx, 6, TrustedRkyv::<u32, bytes::Bytes>::new(archive(6).into()))?;
    space.update(&mut tx, 1, Some(TrustedRkyvRef::<u32>::new(&archive(7))), ReturnType::NewValue)?;
    tx.commit()??;

    let values: Vec<u32> = space.iter_values(&NoTx).map(|value| value?.deserialize()).collect::<Result<_>>()?;
    assert_eq!(values, [7, 2, 1, 4, 5, 6]);
    Ok(())
}

#[test]
fn rkyv_spaces_store_a_value_its_reference_or_its_archive() -> Result<()> {
    let (db, _dir) = open::<Kinds>()?;
    check_rkyv_inputs(&db.handle(), &db.test.rkyv)
}

/// A store value that only reads back from 4 bytes, which 9 is stored in one of, and that `u32::MAX` can't be stored as
#[derive(Debug, PartialEq, migrateable::HashedTypeDef)]
#[cfg_attr(feature = "overseer", derive(zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type))]
struct Checked(u32);

impl TryFrom<Slice> for Checked {
    type Error = anyhow::Error;

    fn try_from(stored: Slice) -> Result<Self> {
        Ok(Self(u32::from_be_bytes(stored[..].try_into().map_err(|_| anyhow!("not 4 bytes"))?)))
    }
}

impl TryFrom<Checked> for Slice {
    type Error = anyhow::Error;

    fn try_from(value: Checked) -> Result<Self> {
        match value.0 {
            u32::MAX => Err(anyhow!("too big")),
            9 => Ok(Slice::from(&[9][..])),
            number => Ok(bytes(number)),
        }
    }
}

#[derive(SpaceGroup)]
struct Checks {
    checked: StoreSpace<u32, Checked>,
}

fn fails<T>(result: Result<T>, why: &str) {
    match result {
        Ok(_) => panic!("expected it to fail with {why:?}"),
        Err(error) => assert_eq!(error.to_string(), why),
    }
}

#[test]
fn values_that_dont_decode_or_encode_fail_and_leave_the_rows_as_they_were() -> Result<()> {
    use ReturnType::{NewValue, OldValue};

    let (db, _dir) = open::<Checks>()?;
    let space = &db.test.checked;
    let mut tx = db.write_tx()?;
    space.insert(&mut tx, 1, Checked(1))?;
    // Row 2 doesn't read back as a `Checked`, and row 3 is missing
    space.insert(&mut tx, 2, Checked(9))?;
    let unchanged = |tx: &OptimisticWriteTx| -> Result<()> {
        assert_eq!(space.get(tx, 1)?, Some(Checked(1)));
        assert_eq!(space.size_of(tx, 2)?, Some(1), "the row that doesn't read back holds its one byte");
        assert!(!space.contains_key(tx, 3)?);
        Ok(())
    };
    let too_big = || Some(Checked(u32::MAX));

    // What the update or insert would store can't be stored
    fails(space.insert(&mut tx, 3, Checked(u32::MAX)), "too big");
    fails(space.update(&mut tx, 1, too_big(), NewValue), "too big");
    fails(space.update_with(&mut tx, 1, |_| too_big(), NewValue), "too big");
    fails(space.try_update_with(&mut tx, 1, |_| Ok(too_big()), NewValue), "too big");
    fails(space.update_or_insert(&mut tx, 1, |_| too_big(), None::<Checked>, NewValue), "too big");
    fails(space.update_or_insert(&mut tx, 1, |old| Some(Checked(old.0 + 1)), too_big(), NewValue), "too big");
    fails(space.update_or_insert(&mut tx, 3, Some, too_big(), NewValue), "too big");
    fails(space.update_or_insert_with(&mut tx, 3, Some, too_big, NewValue), "too big");
    fails(space.try_update_or_insert(&mut tx, 1, |_| Ok(too_big()), None::<Checked>, NewValue), "too big");
    fails(space.try_update_or_insert(&mut tx, 3, |old| Ok(Some(old)), too_big(), NewValue), "too big");
    fails(space.try_update_or_insert_with(&mut tx, 3, |old| Ok(Some(old)), || Ok(too_big()), NewValue), "too big");
    fails(space.update_fetch(&mut tx, 1, |_| too_big()), "too big");
    fails(space.fetch_update(&mut tx, 3, |_| too_big()), "too big");
    fails(space.try_update_fetch(&mut tx, 1, |_| Ok(too_big())), "too big");
    fails(space.try_fetch_update(&mut tx, 3, |_| Ok(too_big())), "too big");
    unchanged(&tx)?;

    // The stored value doesn't read back, so no closure is called
    let never = |_| -> Option<Checked> { unreachable!("a value that doesn't read back is never handed over") };
    let try_never = |_| -> Result<Option<Checked>> { unreachable!("a value that doesn't read back is never handed over") };
    fails(space.get(&tx, 2), "not 4 bytes");
    fails(space.update_with(&mut tx, 2, never, NewValue), "not 4 bytes");
    fails(space.try_update_with(&mut tx, 2, try_never, NewValue), "not 4 bytes");
    fails(space.update_or_insert(&mut tx, 2, never, Some(Checked(2)), NewValue), "not 4 bytes");
    fails(space.update_or_insert_with(&mut tx, 2, never, || Some(Checked(2)), NewValue), "not 4 bytes");
    fails(space.try_update_or_insert(&mut tx, 2, try_never, Some(Checked(2)), NewValue), "not 4 bytes");
    fails(space.try_update_or_insert_with(&mut tx, 2, try_never, || Ok(Some(Checked(2))), NewValue), "not 4 bytes");
    fails(space.update_fetch(&mut tx, 2, |old| old.and_then(never)), "not 4 bytes");
    fails(space.fetch_update(&mut tx, 2, |old| old.and_then(never)), "not 4 bytes");
    fails(space.try_update_fetch(&mut tx, 2, |old| old.map_or(Ok(None), try_never)), "not 4 bytes");
    fails(space.try_fetch_update(&mut tx, 2, |old| old.map_or(Ok(None), try_never)), "not 4 bytes");
    unchanged(&tx)?;
    let values: Vec<_> = space.iter_values(&tx).map(|value| value.map_err(|error| error.to_string())).collect();
    assert_eq!(values, [Ok(Checked(1)), Err("not 4 bytes".to_owned())]);

    // `update` and `take` don't read the old value to write, so they write, then fail handing it back
    assert_eq!(space.update(&mut tx, 2, Some(Checked(2)), NewValue)?, Some(Checked(2)));
    space.insert(&mut tx, 2, Checked(9))?;
    fails(space.update(&mut tx, 2, Some(Checked(2)), OldValue), "not 4 bytes");
    assert_eq!(space.get(&tx, 2)?, Some(Checked(2)));
    space.insert(&mut tx, 2, Checked(9))?;
    fails(space.take(&mut tx, 2), "not 4 bytes");
    assert!(!space.contains_key(&tx, 2)?);
    Ok(())
}
