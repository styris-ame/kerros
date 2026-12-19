//! Every read and write of the spaces of rows, shared and dedicated, against a model the rng drives
//!
//! Each read is compared with the model through the transaction and outside it, and the raw rows with what the model
//! says is stored.

use std::collections::BTreeMap;
use std::ops::Bound::{self, Excluded, Included, Unbounded};

use anyhow::{Result, anyhow, ensure};
use easy_rkyv::{Rkyv, TrustedRkyvImpl};
use kerros::prelude::*;
use kerros::testkit::world::{ContactKeyV2, NoteKeyV3, NoteV1, Solo, dedicated};
use kerros::testkit::{Rng, TempStore, assert_none, env_or, seed};
use kerros::{
    AliasSpace, DataGuard, IntoStored, NoTx, OptimisticWriteTx, Prefix, Readable, ReturnType, RkyvSpace, Row, Slice, SpaceGroup,
    SpaceKey, StoreSpace, encode_key,
};

type Key = NoteKeyV3;

/// What a space of each kind stores for the model's number `number`, and how it reads it back
trait Kind: WriteSpace<Key = Key> + 'static {
    type In: IntoStored<Self::Codec>;

    fn value(number: u32) -> Self::In;

    fn number(value: Self::Value) -> Result<u32>;

    fn number_ref(value: Self::ValueRef<'_>) -> Result<u32>;

    /// The bytes it's stored as
    fn stored(number: u32) -> Vec<u8>;
}

type Notes = RkyvSpace<Key, NoteV1>;
type Bytes = StoreSpace<Key, Slice>;
type Aliases = AliasSpace<Key, ContactKeyV2>;

fn note(number: u32) -> NoteV1 {
    NoteV1 {
        text: number.to_string(),
    }
}

impl Kind for Notes {
    type In = NoteV1;

    fn value(number: u32) -> NoteV1 {
        note(number)
    }

    fn number(value: Self::Value) -> Result<u32> {
        Ok(value.deserialize_untrusted()?.text.parse()?)
    }

    fn number_ref(value: Self::ValueRef<'_>) -> Result<u32> {
        Ok(value.deserialize_untrusted()?.text.parse()?)
    }

    fn stored(number: u32) -> Vec<u8> {
        Rkyv::serialize(&note(number)).expect("a note archives").to_vec()
    }
}

impl Kind for Bytes {
    type In = Slice;

    fn value(number: u32) -> Slice {
        Slice::from(Self::stored(number))
    }

    fn number(value: Slice) -> Result<u32> {
        Ok(std::str::from_utf8(&value)?.trim_start_matches('v').parse()?)
    }

    fn number_ref(value: Slice) -> Result<u32> {
        Self::number(value)
    }

    fn stored(number: u32) -> Vec<u8> {
        format!("v{number}").into_bytes()
    }
}

fn contact(number: u32) -> ContactKeyV2 {
    ContactKeyV2 {
        id: number.into(),
    }
}

impl Kind for Aliases {
    type In = ContactKeyV2;

    fn value(number: u32) -> ContactKeyV2 {
        contact(number)
    }

    fn number(value: Self::Value) -> Result<u32> {
        Ok(value.get().id.try_into()?)
    }

    fn number_ref(value: Self::ValueRef<'_>) -> Result<u32> {
        Ok(value.get().id.try_into()?)
    }

    fn stored(number: u32) -> Vec<u8> {
        encode_key(&contact(number))
    }
}

#[derive(SpaceGroup)]
struct Kinds {
    notes: Notes,
    bytes: Bytes,
    aliases: Aliases,
    #[space(options = dedicated())]
    dedicated_notes: Notes,
    #[space(options = dedicated())]
    dedicated_bytes: Bytes,
    #[space(options = dedicated())]
    dedicated_aliases: Aliases,
}

const NAMES: [&str; 6] = ["notes", "bytes", "aliases", "dedicated_notes", "dedicated_bytes", "dedicated_aliases"];

/// Runs `$body`, generic over the space's type, with `$space` bound to the `$which`th space of `$kinds`
macro_rules! each_space {
    ($kinds:expr, $which:expr, |$space:ident| $body:expr) => {
        match $which {
            0 => {
                let $space = &$kinds.notes;
                $body
            }
            1 => {
                let $space = &$kinds.bytes;
                $body
            }
            2 => {
                let $space = &$kinds.aliases;
                $body
            }
            3 => {
                let $space = &$kinds.dedicated_notes;
                $body
            }
            4 => {
                let $space = &$kinds.dedicated_bytes;
                $body
            }
            _ => {
                let $space = &$kinds.dedicated_aliases;
                $body
            }
        }
    };
}

/// A space's rows as the model has them, by the key's stored bytes, so in stored order
type Model = BTreeMap<Vec<u8>, (Key, u32)>;

/// A range bound as the model reads it: the stored bytes of its prefix, and whether that's a whole key
type ModelBound = Bound<(Vec<u8>, bool)>;

/// The keys the run draws from: few enough to hit the same ones often, with every field at its edges
struct Domain {
    contacts: Vec<u64>,
    ats: Vec<u64>,
    seqs: Vec<u16>,
}

impl Domain {
    fn small() -> Self {
        Self {
            contacts: vec![0, 1, 2, u64::MAX],
            ats: vec![0, 7, u64::MAX],
            seqs: vec![0, 0xFF, u16::MAX],
        }
    }

    fn wide() -> Self {
        Self {
            contacts: vec![0, 1, 2, 3, 0xFF, 0x100, u64::MAX - 1, u64::MAX],
            ats: vec![0, 1, 7, 0xFFFF, u64::MAX],
            seqs: vec![0, 1, 0xFF, 0x100, u16::MAX],
        }
    }

    fn key(&self, rng: &mut Rng) -> Key {
        Key {
            contact: *rng.pick(&self.contacts, "contact"),
            at: *rng.pick(&self.ats, "at"),
            seq: *rng.pick(&self.seqs, "seq"),
        }
    }

    /// A prefix of some key, from every key to one whole key, with its stored bytes and whether it's a whole key, as
    /// the model works them out from the key's encoding: storekey writes each of these fields at its full width
    fn prefix(&self, rng: &mut Rng) -> (Prefix<Key>, Vec<u8>, bool) {
        let key = self.key(rng);
        let bytes = encode_key(&key);
        match rng.below(5, "prefix") {
            0 => (Prefix::all(), Vec::new(), false),
            1 => (Prefix::new(key.contact), bytes[..8].to_vec(), false),
            2 => (Prefix::new((key.contact,)), bytes[..8].to_vec(), false),
            3 => (Prefix::new((key.contact, key.at)), bytes[..16].to_vec(), false),
            _ => (Prefix::new(key.clone()), bytes, true),
        }
    }

    fn bound(&self, rng: &mut Rng) -> (Bound<Prefix<Key>>, ModelBound) {
        match rng.below(3, "bound") {
            0 => (Unbounded, Unbounded),
            1 => {
                let (prefix, bytes, whole) = self.prefix(rng);
                (Included(prefix), Included((bytes, whole)))
            }
            _ => {
                let (prefix, bytes, whole) = self.prefix(rng);
                (Excluded(prefix), Excluded((bytes, whole)))
            }
        }
    }
}

/// Whether the key stored as `key` is in the range, worked out from bytes alone: a whole key bound is that key, and a
/// bound of leading fields stands for every key under them
fn in_range(key: &[u8], start: &ModelBound, end: &ModelBound) -> bool {
    let after_start = match start {
        Unbounded => true,
        Included((bytes, _)) => key >= bytes.as_slice(),
        Excluded((bytes, true)) => key > bytes.as_slice(),
        Excluded((bytes, false)) => key > bytes.as_slice() && !key.starts_with(bytes),
    };
    let before_end = match end {
        Unbounded => true,
        Included((bytes, true)) => key <= bytes.as_slice(),
        Included((bytes, false)) => key < bytes.as_slice() || key.starts_with(bytes),
        Excluded((bytes, _)) => key < bytes.as_slice(),
    };
    after_start && before_end
}

fn expected(model: &Model, keep: impl Fn(&[u8]) -> bool) -> Vec<(Key, u32)> {
    model.iter().filter(|(bytes, _)| keep(bytes)).map(|(_, row)| row.clone()).collect()
}

fn rows<S: Kind>(scan: impl Iterator<Item = Result<Row<S>>>) -> Result<Vec<(Key, u32)>> {
    scan.map(|row| {
        let (key, value) = row?;
        Ok((key.get(), S::number(value)?))
    })
    .collect()
}

fn keys(scan: impl Iterator<Item = Result<SpaceKey<Key>>>) -> Result<Vec<Key>> {
    scan.map(|key| Ok(key?.get())).collect()
}

fn values<S: Kind>(scan: impl Iterator<Item = Result<S::Value>>) -> Result<Vec<u32>> {
    scan.map(|value| S::number(value?)).collect()
}

/// Reads each guard one of the three ways it can be read, its whole row, its key or its value, and checks it against
/// the model
fn check_guarded<S: Kind>(what: &str, scan: impl Iterator<Item = DataGuard<S>>, expected: &[(Key, u32)]) -> Result<()> {
    let mut count = 0;
    for (index, guard) in scan.enumerate() {
        let (key, number) = expected.get(index).ok_or_else(|| anyhow!("{what} read more than {} guards", expected.len()))?;
        let read = match index % 3 {
            0 => {
                let (read_key, value) = guard.into_inner()?;
                read_key.get() == *key && S::number(value)? == *number
            }
            1 => guard.key()?.get() == *key,
            _ => S::number(guard.value()?)? == *number,
        };
        ensure!(read, "{what}'s guard {index} doesn't read as {key:?} holding {number}");
        count += 1;
    }
    ensure!(count == expected.len(), "{what} read {count} guards, not {}", expected.len());
    Ok(())
}

/// Compares what a scan read with what the model expects
fn same(what: &str, read: Vec<(Key, u32)>, expected: &[(Key, u32)]) -> Result<()> {
    ensure!(read == expected, "{what} read {read:?}, but the model holds {expected:?}");
    Ok(())
}

/// The keys and values a scan should read, forward and from its end
fn check_scan<S: Kind>(
    what: &str,
    expected: &[(Key, u32)],
    pairs: impl Fn() -> Box<dyn DoubleEndedIterator<Item = Result<Row<S>>>>,
    keys_scan: impl Fn() -> Box<dyn DoubleEndedIterator<Item = Result<SpaceKey<Key>>>>,
    values_scan: impl Fn() -> Box<dyn DoubleEndedIterator<Item = Result<S::Value>>>,
) -> Result<()> {
    let reversed: Vec<(Key, u32)> = expected.iter().rev().cloned().collect();
    same(what, rows::<S>(pairs())?, expected)?;
    same(&format!("{what}, reversed"), rows::<S>(pairs().rev())?, &reversed)?;
    let expected_keys: Vec<Key> = expected.iter().map(|(key, _)| key.clone()).collect();
    let read_keys = keys(keys_scan())?;
    ensure!(read_keys == expected_keys, "{what}'s keys read {read_keys:?}, but the model holds {expected_keys:?}");
    let mut read_back = keys(keys_scan().rev())?;
    read_back.reverse();
    ensure!(read_back == expected_keys, "{what}'s keys, reversed, read {read_back:?}");
    let expected_values: Vec<u32> = expected.iter().map(|(_, number)| *number).collect();
    let read_values = values::<S>(values_scan())?;
    ensure!(
        read_values == expected_values,
        "{what}'s values read {read_values:?}, but the model holds {expected_values:?}"
    );
    let mut read_back = values::<S>(values_scan().rev())?;
    read_back.reverse();
    ensure!(read_back == expected_values, "{what}'s values, reversed, read {read_back:?}");

    // Mixing ends meets in the middle without reading a row twice
    let mut scan = pairs();
    let mut met = Vec::new();
    let mut back = Vec::new();
    loop {
        match (scan.next(), scan.next_back()) {
            (Some(front), Some(end)) => {
                met.push(front?);
                back.push(end?);
            }
            (Some(front), None) => met.push(front?),
            (None, Some(end)) => back.push(end?),
            (None, None) => break,
        }
    }
    met.extend(back.into_iter().rev());
    same(&format!("{what}, from both ends"), rows::<S>(met.into_iter().map(Ok))?, expected)
}

/// Every read of `space` against `model`, through `tx`
fn check<S: Kind>(space: &S, tx: &impl Readable, model: &Model, domain: &Domain, rng: &mut Rng) -> Result<()> {
    let all = expected(model, |_| true);
    ensure!(space.len(tx)? == all.len(), "`len` is {}, but the model holds {} rows", space.len(tx)?, all.len());
    ensure!(space.is_empty(tx)? == all.is_empty(), "`is_empty` disagrees with the model's {} rows", all.len());
    let first = space.first_key_value(tx).map(|guard| guard.into_inner()).transpose()?;
    let first = first.map(|(key, value)| Ok::<_, anyhow::Error>((key.get(), S::number(value)?))).transpose()?;
    ensure!(first.as_ref() == all.first(), "`first_key_value` is {first:?}, not {:?}", all.first());
    let last = space.last_key_value(tx).map(|guard| guard.into_inner()).transpose()?;
    let last = last.map(|(key, value)| Ok::<_, anyhow::Error>((key.get(), S::number(value)?))).transpose()?;
    ensure!(last.as_ref() == all.last(), "`last_key_value` is {last:?}, not {:?}", all.last());

    check_scan::<S>(
        "`iter`",
        &all,
        || Box::new(space.iter(tx)),
        || Box::new(space.iter_keys(tx)),
        || Box::new(space.iter_values(tx)),
    )?;
    check_guarded("`iter_guarded`", space.iter_guarded(tx), &all)?;
    let reversed: Vec<(Key, u32)> = all.iter().rev().cloned().collect();
    check_guarded("`iter_guarded`, reversed", space.iter_guarded(tx).rev(), &reversed)?;

    for _ in 0..4 {
        let key = domain.key(rng);
        let stored = model.get(&encode_key(&key)).map(|(_, number)| *number);
        let got = space.get(tx, &key)?.map(S::number).transpose()?;
        ensure!(got == stored, "`get` of {key:?} is {got:?}, not {stored:?}");
        ensure!(space.contains_key(tx, &key)? == stored.is_some(), "`contains_key` of {key:?} disagrees");
        let size = stored.map(|number| S::stored(number).len() as u32);
        ensure!(space.size_of(tx, &key)? == size, "`size_of` of {key:?} isn't {size:?}");
    }

    let (prefix, bytes, _) = domain.prefix(rng);
    let under: Vec<(Key, u32)> = expected(model, |key| key.starts_with(&bytes));
    let what = format!("the scan under {prefix:?}");
    check_scan::<S>(
        &what,
        &under,
        || Box::new(space.iter_prefixed(tx, prefix.clone())),
        || Box::new(space.iter_keys_prefixed(tx, prefix.clone())),
        || Box::new(space.iter_values_prefixed(tx, prefix.clone())),
    )?;
    let first = space
        .first_prefixed(tx, prefix.clone())?
        .map(|(key, value)| Ok::<_, anyhow::Error>((key.get(), S::number(value)?)));
    ensure!(first.transpose()?.as_ref() == under.first(), "{what}: `first_prefixed` isn't {:?}", under.first());
    ensure!(space.contains_prefixed(tx, prefix.clone())? == !under.is_empty(), "{what}: `contains_prefixed` disagrees");
    check_guarded(&what, space.iter_guarded_prefixed(tx, prefix.clone()), &under)?;

    for _ in 0..2 {
        let (start, start_bytes) = domain.bound(rng);
        let (end, end_bytes) = domain.bound(rng);
        let inside = expected(model, |key| in_range(key, &start_bytes, &end_bytes));
        let range = (start, end);
        let what = format!("the range {range:?}");
        check_scan::<S>(
            &what,
            &inside,
            || Box::new(space.range(tx, range.clone())),
            || Box::new(space.range_keys(tx, range.clone())),
            || Box::new(space.range_values(tx, range.clone())),
        )?;
        check_guarded(&what, space.range_guarded(tx, range.clone()), &inside)?;
    }

    if rng.chance(20, "pages") {
        check_pages(space, tx, model, domain, rng)?;
    }
    Ok(())
}

/// Pages through the space, and through the keys under one prefix, forward and backward, each page starting just past
/// the last key the one before it read
fn check_pages<S: Kind>(space: &S, tx: &impl Readable, model: &Model, domain: &Domain, rng: &mut Rng) -> Result<()> {
    let size = 1 + rng.below(4, "page size");
    let (prefix, bytes, _) = domain.prefix(rng);
    let under: Vec<Key> = expected(model, |key| key.starts_with(&bytes)).into_iter().map(|(key, _)| key).collect();

    let mut forward = Vec::new();
    let mut last: Option<Key> = None;
    loop {
        let start = last.clone().map_or(Included(prefix.clone()), |key| Excluded(Prefix::new(key)));
        let page = keys(space.range_keys(tx, (start, Included(prefix.clone()))).take(size))?;
        ensure!(page.len() <= size, "a page of {size} read {}", page.len());
        let Some(next) = page.last().cloned() else {
            break;
        };
        forward.extend(page);
        last = Some(next);
        ensure!(forward.len() <= under.len(), "paging forward under {prefix:?} read {forward:?}");
    }
    ensure!(forward == under, "paging forward under {prefix:?}, {size} at a time, read {forward:?}, not {under:?}");

    let mut backward = Vec::new();
    let mut last: Option<SpaceKey<Key>> = None;
    loop {
        let end = last.as_ref().map_or(Unbounded, Excluded);
        let page: Vec<SpaceKey<Key>> = space.range_keys(tx, (Unbounded, end)).rev().take(size).collect::<Result<_, _>>()?;
        let Some(next) = page.last().cloned() else {
            break;
        };
        backward.extend(page.iter().map(|key| key.get()));
        last = Some(next);
        ensure!(backward.len() <= model.len(), "paging backward read {backward:?}");
    }
    backward.reverse();
    let all: Vec<Key> = model.values().map(|(key, _)| key.clone()).collect();
    ensure!(backward == all, "paging backward, {size} at a time, read {backward:?}, not {all:?}");
    Ok(())
}

/// What `update`'s return type gives back: the new value or the old one
fn returned(returns_new: bool, old: Option<u32>, new: Option<u32>) -> Option<u32> {
    match returns_new {
        true => new,
        false => old,
    }
}

fn return_type(returns_new: bool) -> ReturnType {
    match returns_new {
        true => ReturnType::NewValue,
        false => ReturnType::OldValue,
    }
}

fn set(model: &mut Model, key: &Key, number: Option<u32>) {
    match number {
        Some(number) => model.insert(encode_key(key), (key.clone(), number)),
        None => model.remove(&encode_key(key)),
    };
}

fn refused() -> anyhow::Error {
    anyhow!("refused by the test")
}

/// One write of a method picked at random, checked against the model and applied to it
fn write<S: Kind>(space: &S, tx: &mut OptimisticWriteTx, model: &mut Model, domain: &Domain, rng: &mut Rng) -> Result<()> {
    let key = domain.key(rng);
    let old = model.get(&encode_key(&key)).map(|(_, number)| *number);
    let number = rng.range(0..1_000_000, "number") as u32;
    let returns_new = rng.chance(50, "returns the new value");
    let removes = rng.chance(25, "the update removes");
    let fails = rng.chance(30, "the closure fails");
    let keeps = rng.chance(75, "a value is given");
    let updated = |old: u32| (!removes).then(|| old.wrapping_add(number) % 1_000_000);
    let read = |value: Option<S::Value>| value.map(S::number).transpose();
    let method = rng.below(15, "method");
    let (new, got) = match method {
        0 => {
            space.insert(tx, &key, S::value(number))?;
            (Some(number), None)
        }
        1 => {
            space.remove(tx, &key);
            (None, None)
        }
        2 => (None, Some(read(space.take(tx, &key)?)? == old)),
        3 => {
            let given = keeps.then_some(number);
            let new = old.and(given);
            let got = read(space.update(tx, &key, given.map(S::value), return_type(returns_new))?)?;
            (new, Some(got == returned(returns_new, old, new)))
        }
        4 | 5 => {
            let mut called = false;
            let fallible = method == 5;
            let result = match fallible {
                false => space.update_with(
                    tx,
                    &key,
                    |value| {
                        called = true;
                        updated(S::number_ref(value).expect("the stored value reads")).map(S::value)
                    },
                    return_type(returns_new),
                ),
                true => space.try_update_with(
                    tx,
                    &key,
                    |value| {
                        called = true;
                        let number = S::number_ref(value)?;
                        match fails {
                            true => Err(refused()),
                            false => Ok(updated(number).map(S::value)),
                        }
                    },
                    return_type(returns_new),
                ),
            };
            ensure!(called == old.is_some(), "the update ran {called} with {old:?} stored");
            match (fallible && fails && old.is_some(), result) {
                (true, Err(_)) => (old, None),
                (true, Ok(_)) => return Err(anyhow!("a failing update succeeded")),
                (false, result) => {
                    let new = old.and_then(updated);
                    (new, Some(read(result?)? == returned(returns_new, old, new)))
                }
            }
        }
        6 | 8 => {
            let given = keeps.then_some(number);
            let fallible = method == 8;
            let result = match fallible {
                false => space.update_or_insert(
                    tx,
                    &key,
                    |value| updated(S::number_ref(value).expect("the stored value reads")).map(S::value),
                    given.map(S::value),
                    return_type(returns_new),
                ),
                true => space.try_update_or_insert(
                    tx,
                    &key,
                    |value| {
                        let number = S::number_ref(value)?;
                        match fails {
                            true => Err(refused()),
                            false => Ok(updated(number).map(S::value)),
                        }
                    },
                    given.map(S::value),
                    return_type(returns_new),
                ),
            };
            match (fallible && fails && old.is_some(), result) {
                (true, Err(_)) => (old, None),
                (true, Ok(_)) => return Err(anyhow!("a failing update succeeded")),
                (false, result) => {
                    let new = old.map_or(given, updated);
                    (new, Some(read(result?)? == returned(returns_new, old, new)))
                }
            }
        }
        7 | 9 => {
            let given = keeps.then_some(number);
            let fallible = method == 9;
            let result = match fallible {
                false => space.update_or_insert_with(
                    tx,
                    &key,
                    |value| updated(S::number_ref(value).expect("the stored value reads")).map(S::value),
                    || given.map(S::value),
                    return_type(returns_new),
                ),
                true => space.try_update_or_insert_with(
                    tx,
                    &key,
                    |value| {
                        let number = S::number_ref(value)?;
                        match fails {
                            true => Err(refused()),
                            false => Ok(updated(number).map(S::value)),
                        }
                    },
                    || match fails {
                        true => Err(refused()),
                        false => Ok(given.map(S::value)),
                    },
                    return_type(returns_new),
                ),
            };
            match (fallible && fails, result) {
                (true, Err(_)) => (old, None),
                (true, Ok(_)) => return Err(anyhow!("a failing update or insert succeeded")),
                (false, result) => {
                    let new = old.map_or(given, updated);
                    (new, Some(read(result?)? == returned(returns_new, old, new)))
                }
            }
        }
        10..=13 => {
            let given = keeps.then_some(number);
            let fetch = |value: Option<u32>| value.map_or(given, updated);
            let new_first = matches!(method, 10 | 12);
            let fallible = method >= 12;
            let result = match (new_first, fallible) {
                (true, false) => space.update_fetch(tx, &key, |value| {
                    fetch(value.map(|value| S::number_ref(value).expect("the stored value reads"))).map(S::value)
                }),
                (false, false) => space.fetch_update(tx, &key, |value| {
                    fetch(value.map(|value| S::number_ref(value).expect("the stored value reads"))).map(S::value)
                }),
                (true, true) => space.try_update_fetch(tx, &key, |value| {
                    let number = value.map(S::number_ref).transpose()?;
                    match fails {
                        true => Err(refused()),
                        false => Ok(fetch(number).map(S::value)),
                    }
                }),
                (false, true) => space.try_fetch_update(tx, &key, |value| {
                    let number = value.map(S::number_ref).transpose()?;
                    match fails {
                        true => Err(refused()),
                        false => Ok(fetch(number).map(S::value)),
                    }
                }),
            };
            match (fallible && fails, result) {
                (true, Err(_)) => (old, None),
                (true, Ok(_)) => return Err(anyhow!("a failing fetch succeeded")),
                (false, result) => {
                    let new = fetch(old);
                    let expected = if new_first {
                        new
                    } else {
                        old
                    };
                    (new, Some(read(result?)? == expected))
                }
            }
        }
        _ => {
            let (prefix, bytes, _) = domain.prefix(rng);
            let under: Vec<Vec<u8>> = model.keys().filter(|key| key.starts_with(&bytes)).cloned().collect();
            let removed = space.remove_prefixed(tx, prefix.clone())?;
            ensure!(removed == under.len(), "`remove_prefixed` of {prefix:?} removed {removed}, not {}", under.len());
            for key in under {
                model.remove(&key);
            }
            return Ok(());
        }
    };
    ensure!(got != Some(false), "method {method} on {key:?} returned other than the model expects, with {old:?} stored");
    set(model, &key, new);
    Ok(())
}

/// Every space's rows as stored, checked against its model
fn check_stored(store: &TempStore, models: &[Model; 6]) -> Result<Vec<String>> {
    let raw = store.raw()?;
    let mut problems = Vec::new();
    for (which, model) in models.iter().enumerate() {
        let stored_as = match which % 3 {
            0 => Notes::stored,
            1 => Bytes::stored,
            _ => Aliases::stored,
        };
        let expected: Vec<(Vec<u8>, Vec<u8>)> =
            model.iter().map(|(key, (_, number))| (key.clone(), stored_as(*number))).collect();
        let name = NAMES[which];
        let stored = raw.space_rows(&format!("test/{name}"))?;
        if stored != expected {
            problems.push(format!("`{name}` stores {stored:?}, but its model {expected:?}"));
        }
    }
    problems.extend(raw.audit()?);
    Ok(problems)
}

/// Writes at random in `rounds` transactions, each committed or dropped, checking every read after each write and each
/// transaction, and reopening the store now and then
fn run(rounds: usize, domain: Domain) -> Result<()> {
    let store = TempStore::new()?;
    let mut rng = Rng::new(seed());
    let mut models: [Model; 6] = Default::default();
    let mut db = store.open::<Solo<Kinds>>()?;
    for round in 0..rounds {
        rng.step(format!("round {round}"));
        if rng.chance(3, "reopen") {
            drop(db);
            db = store.open::<Solo<Kinds>>()?;
        }
        let spaces = &db.test;
        let mut tx = db.write_tx()?;
        let mut pending = models.clone();
        for _ in 0..=rng.below(6, "writes") {
            let which = rng.below(6, "space");
            let checked = each_space!(spaces, which, |space| {
                write(space, &mut tx, &mut pending[which], &domain, &mut rng)
                    .and_then(|()| check(space, &tx, &pending[which], &domain, &mut rng))
            });
            if let Err(error) = checked {
                panic!("{}", rng.report(format!("`{}`: {error:#}", NAMES[which])));
            }
        }
        match rng.chance(15, "dropped") {
            true => drop(tx),
            false => {
                tx.commit()??;
                models = pending;
            }
        }
        for which in 0..6 {
            let checked = each_space!(spaces, which, |space| check(space, &NoTx, &models[which], &domain, &mut rng));
            if let Err(error) = checked {
                panic!("{}", rng.report(format!("`{}`, committed: {error:#}", NAMES[which])));
            }
        }
    }
    drop(db);
    assert_none("the stored rows", &check_stored(&store, &models)?);
    println!("rows held at the end: {:?}", models.iter().map(Model::len).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn every_read_and_write_of_every_row_space_matches_a_model_shared_and_dedicated() -> Result<()> {
    run(env_or("TESTKIT_ROUNDS", 250), Domain::small())
}

#[test]
#[ignore = "stress"]
fn stress_every_read_and_write_of_every_row_space_matches_a_model() -> Result<()> {
    run(env_or("TESTKIT_ROUNDS", 5_000), Domain::wide())
}
