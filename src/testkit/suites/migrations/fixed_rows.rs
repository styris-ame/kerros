//! Rows given as they are, by `Build::rows` and `Build::one`: alone, chained before and after a scanned source under
//! each collision rule, beside split targets that share a pass, keys that encode alike, the consumed-source check, and a
//! crash mid-build

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write;

use anyhow::Result;
use kerros::testkit::migrate::seed;
use kerros::testkit::probe::take_scans;
use kerros::testkit::world::*;
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening, rows, run_migration};
use kerros::{Add, Build, Change, Collision, Flag, Key, Migration, Remove, RkyvSpace, Schema, Slot, SpaceGroup, encode_key};
use migrateable::HashedTypeDef;

use super::*;

type Words = RkyvSpace<u32, String>;

/// The old words: every even key below 20,000
fn old_words() -> Vec<(u32, String)> {
    (0..10_000).map(|n| (2 * n, format!("old {}", 2 * n))).collect()
}

/// Fixed words under every third key below 30,000, a third of them under a key an old word has
fn clashing_words() -> BTreeMap<u32, String> {
    (0..10_000).map(|n| (3 * n, format!("fixed {}", 3 * n))).collect()
}

/// Fixed words under odd keys, none of which an old word has
fn apart_words() -> BTreeMap<u32, String> {
    (0..10_000).map(|n| (2 * n + 1, format!("fixed {}", 2 * n + 1))).collect()
}

thread_local! {
    /// The fixed words the migrations below build from
    static FIXED: RefCell<BTreeMap<u32, String>> = const { RefCell::new(BTreeMap::new()) };
}

fn fixed<'a>() -> Build<'a, u32, String> {
    Build::rows(FIXED.with_borrow(Clone::clone))
}

/// Joins two values of one key in the order they arrived
fn joined<'a>() -> Collision<'a, u32, String> {
    Collision::Merge(Box::new(|_, first, second| Ok(format!("{first}, then {second}"))))
}

/// What a merge with [`joined`] leaves of `sources`, chained in order
fn merged(sources: [Vec<(u32, String)>; 2]) -> Vec<(u32, String)> {
    let mut merged = BTreeMap::new();
    for (key, value) in sources.into_iter().flatten() {
        let value = match merged.remove(&key) {
            Some(first) => format!("{first}, then {value}"),
            None => value,
        };
        merged.insert(key, value);
    }
    merged.into_iter().collect()
}

/// The words given as they are
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FixedWords {
    words: Add<Words>,
}

impl Migration for FixedWords {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            words: fixed(),
        }
    }
}

/// The fixed words, then the old ones, joined
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FixedThenScanned {
    words: Remove<Words>,
    merged: Add<Words>,
}

impl Migration for FixedThenScanned {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            merged: fixed().chain(old.words.copy()).on_collision(joined()),
        }
    }
}

/// The old words, then the fixed ones, joined
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ScannedThenFixed {
    words: Remove<Words>,
    merged: Add<Words>,
}

impl Migration for ScannedThenFixed {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            merged: old.words.copy().chain(fixed()).on_collision(joined()),
        }
    }
}

/// The fixed words, then the old ones, failing on a key that comes twice
#[derive(Migration)]
#[migration(group = contacts)]
pub struct FixedThenScannedOnce {
    words: Remove<Words>,
    merged: Add<Words>,
}

impl Migration for FixedThenScannedOnce {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            merged: fixed().chain(old.words.copy()).on_collision(Collision::Fail),
        }
    }
}

/// The old words, then the fixed ones, failing on a key that comes twice
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ScannedThenFixedOnce {
    words: Remove<Words>,
    merged: Add<Words>,
}

impl Migration for ScannedThenFixedOnce {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            merged: old.words.copy().chain(fixed()).on_collision(Collision::Fail),
        }
    }
}

#[test]
fn fixed_rows_alone_are_built_as_they_are_reading_nothing() -> Result<()> {
    FIXED.set(clashing_words());
    take_scans();
    let migrated = run_migration::<FixedWords>()?.run()?;
    assert!(take_scans().is_empty(), "nothing is scanned");
    migrated.assert_rows::<Words>("contacts/words", clashing_words())?;
    audited(&migrated)?;

    FIXED.set(BTreeMap::new());
    let migrated = run_migration::<FixedWords>()?.run()?;
    migrated.assert_rows::<Words>("contacts/words", [])?;
    audited(&migrated)
}

#[test]
fn fixed_rows_arrive_at_their_place_in_the_chain_under_merge() -> Result<()> {
    FIXED.set(clashing_words());
    let fixed: Vec<(u32, String)> = clashing_words().into_iter().collect();

    let migrated = run_migration::<FixedThenScanned>()?.seed::<Words>("contacts/words", old_words())?.run()?;
    migrated.assert_rows::<Words>("contacts/merged", merged([fixed.clone(), old_words()]))?;
    assert_eq!(migrated.rows::<Words>("contacts/merged")?[0], (0, "fixed 0, then old 0".to_owned()));
    audited(&migrated)?;

    let migrated = run_migration::<ScannedThenFixed>()?.seed::<Words>("contacts/words", old_words())?.run()?;
    migrated.assert_rows::<Words>("contacts/merged", merged([old_words(), fixed]))?;
    assert_eq!(migrated.rows::<Words>("contacts/merged")?[0], (0, "old 0, then fixed 0".to_owned()));
    audited(&migrated)
}

#[test]
fn fixed_rows_under_fail_are_built_beside_a_scanned_source_and_fail_on_a_shared_key_naming_it() -> Result<()> {
    FIXED.set(apart_words());
    let all = || old_words().into_iter().chain(apart_words());
    let migrated = run_migration::<FixedThenScannedOnce>()?.seed::<Words>("contacts/words", old_words())?.run()?;
    migrated.assert_rows::<Words>("contacts/merged", all())?;
    audited(&migrated)?;
    let migrated = run_migration::<ScannedThenFixedOnce>()?.seed::<Words>("contacts/words", old_words())?.run()?;
    migrated.assert_rows::<Words>("contacts/merged", all())?;
    audited(&migrated)?;

    FIXED.set(clashing_words());
    let failed = run_migration::<FixedThenScannedOnce>()?.seed::<Words>("contacts/words", old_words())?.failure()?;
    assert_eq!(
        failed.error,
        "migration `FixedThenScannedOnce`, building `contacts/merged` from `contacts/words`, at the key 00000000: \
         `contacts/merged` already has the key 00000000, and its rule is `Collision::Fail`"
    );
    assert_thrown_away(&failed)?;
    let failed = run_migration::<ScannedThenFixedOnce>()?.seed::<Words>("contacts/words", old_words())?.failure()?;
    assert_eq!(
        failed.error,
        "migration `ScannedThenFixedOnce`, building `contacts/merged` from fixed rows: `contacts/merged` already has the \
         key 00000000, and its rule is `Collision::Fail`"
    );
    assert_thrown_away(&failed)
}

/// The fixed notes, each under a key of a pinned note, which they win over
fn starred_notes(notes: &[(NoteKeyV1, NoteV2)]) -> BTreeMap<NoteKeyV1, NoteV2> {
    let starred = |(key, note): &(NoteKeyV1, NoteV2)| {
        let note = NoteV2 {
            text: format!("Starred: {}", note.text),
            pinned: true,
        };
        (key.clone(), note)
    };
    notes.iter().filter(|(_, note)| note.pinned).step_by(3).map(starred).collect()
}

thread_local! {
    /// The fixed notes [`SplitBesideFixed`] starts its starred notes with
    static STARRED: RefCell<BTreeMap<NoteKeyV1, NoteV2>> = const { RefCell::new(BTreeMap::new()) };
}

/// Notes split into the pinned and the rest in one pass, and the starred ones, fixed rows first and then the pinned
#[derive(Migration)]
#[migration(group = contacts)]
pub struct SplitBesideFixed {
    notes: Remove<NotesV2>,
    pinned: Add<NotesV2>,
    loose: Add<NotesV2>,
    starred: Add<NotesV2>,
}

impl Migration for SplitBesideFixed {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            pinned: old.notes.filter_map(|_, note| Ok(note.pinned.then_some(note))),
            loose: old.notes.filter_map(|_, note| Ok((!note.pinned).then_some(note))),
            starred: Build::rows(STARRED.with_borrow(Clone::clone))
                .chain(old.notes.filter_map(|_, note| Ok(note.pinned.then_some(note))))
                .on_collision(Collision::Merge(Box::new(|_, first, _| Ok(first)))),
        }
    }
}

#[test]
fn a_target_with_fixed_rows_never_joins_the_pass_of_a_split_it_shares_a_source_with() -> Result<()> {
    let notes = notes_v2(5_000);
    let starred = starred_notes(&notes);
    assert!(starred.len() > 100);
    STARRED.set(starred.clone());
    let seeded = run_migration::<SplitBesideFixed>()?.seed::<NotesV2>("contacts/notes", notes.clone())?;
    take_scans();
    let migrated = seeded.run()?;
    assert_eq!(
        take_scans(),
        BTreeMap::from([("contacts/notes", 2 * notes.len() as u64)]),
        "the split's pass, and the starred notes' own"
    );

    let (pinned, loose): (Vec<_>, Vec<_>) = notes.into_iter().partition(|(_, note)| note.pinned);
    let mut expected: BTreeMap<NoteKeyV1, NoteV2> = pinned.iter().cloned().collect();
    expected.extend(starred);
    migrated.assert_rows::<NotesV2>("contacts/pinned", pinned)?;
    migrated.assert_rows::<NotesV2>("contacts/loose", loose)?;
    migrated.assert_rows::<NotesV2>("contacts/starred", expected)?;
    audited(&migrated)
}

/// A name ordered by case, but stored lowercase, like a key type with a hand-written `Ord` that tells apart keys that
/// encode alike
#[derive(storekey::BorrowDecode, HashedTypeDef, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Caseless {
    name: String,
}

impl<F> storekey::Encode<F> for Caseless {
    fn encode<W: Write>(&self, writer: &mut storekey::Writer<W>) -> Result<(), storekey::EncodeError> {
        <String as storekey::Encode<F>>::encode(&self.name.to_lowercase(), writer)
    }
}

impl Key for Caseless {
    type Borrowed<'a> = Self;
}

fn caseless(name: &str) -> Caseless {
    Caseless {
        name: name.to_owned(),
    }
}

/// Names whose keys, `Ada` and `ada`, are two in the map but one once encoded
#[derive(Migration)]
#[migration(group = contacts)]
pub struct CaselessNames {
    names: Add<RkyvSpace<Caseless, u32>>,
}

impl Migration for CaselessNames {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            names: Build::rows(BTreeMap::from([(caseless("Ada"), 1), (caseless("Grace"), 2), (caseless("ada"), 3)])),
        }
    }
}

#[test]
fn two_fixed_rows_whose_keys_encode_alike_fail_the_migration_naming_the_key() -> Result<()> {
    let failed = run_migration::<CaselessNames>()?.seed::<Words>("contacts/words", old_words())?.failure()?;
    assert_eq!(
        failed.error,
        format!(
            "migration `CaselessNames`, building `contacts/names` from fixed rows: two fixed rows have keys that encode \
             alike, as {}",
            hex::encode(encode_key(&caseless("ada")))
        )
    );
    assert_thrown_away(&failed)
}

/// Words started over from fixed rows, reading none of the old ones
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ResetWords {
    words: Change<Words, Words>,
}

impl Migration for ResetWords {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            words: fixed(),
        }
    }
}

/// Words removed, and fixed rows in their place, which take none of them over
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReplaceWords {
    words: Remove<Words>,
    merged: Add<Words>,
}

impl Migration for ReplaceWords {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            merged: fixed(),
        }
    }
}

#[test]
fn fixed_rows_never_take_an_old_space_s_rows_over() -> Result<()> {
    FIXED.set(clashing_words());
    let failed = run_migration::<ResetWords>()?.seed::<Words>("contacts/words", old_words())?.failure()?;
    assert_eq!(
        failed.error,
        "migration `ResetWords` changes `contacts/words`, but its builder doesn't read its old rows (it's \
         `Build::empty()`, fixed rows or built from other spaces). Use `Discard` and declare it again if it's meant to \
         start over."
    );
    assert_eq!(failed.written()?, Vec::<String>::new(), "the refusal wrote nothing");

    let failed = run_migration::<ReplaceWords>()?.seed::<Words>("contacts/words", old_words())?.failure()?;
    assert_eq!(
        failed.error,
        "migration `ReplaceWords` removes `contacts/words`, but no builder reads its rows. If a builder reads them by \
         key, add `.consuming(&old.words)` to it. Use `Discard` if they're meant to be dropped."
    );
    assert_eq!(failed.written()?, Vec::<String>::new(), "the refusal wrote nothing");
    Ok(())
}

/// A counter and a flag, each given its one row
#[derive(Migration)]
#[migration(group = contacts)]
pub struct OneEach {
    counter: Add<Slot<u64>>,
    seen: Add<Flag>,
}

impl Migration for OneEach {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            counter: Build::one(7),
            seen: Build::one(()),
        }
    }
}

#[test]
fn one_row_sets_a_slot_and_a_flag() -> Result<()> {
    let migrated = run_migration::<OneEach>()?.run()?;
    migrated.assert_rows::<Slot<u64>>("contacts/counter", [((), 7)])?;
    migrated.assert_rows::<Flag>("contacts/seen", [((), ())])?;
    audited(&migrated)
}

#[derive(SpaceGroup)]
pub struct WordSpaces {
    pub words: Words,
}

#[derive(Schema)]
pub struct WordsBefore {
    pub contacts: WordSpaces,
}

/// Rows enough past what a batch holds for the build to commit a few batches of them
fn many_words() -> BTreeMap<u32, String> {
    (100_000..120_000).map(|key| (key, format!("fixed {key}"))).collect()
}

/// The old words, then many fixed ones
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ManyMoreWords {
    words: Change<Words, Words>,
}

impl Migration for ManyMoreWords {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            words: old.words.copy().chain(Build::rows(many_words())).on_collision(Collision::Fail),
        }
    }
}

#[derive(Schema)]
#[schema(migrations = [ManyMoreWords])]
pub struct WordsAfter {
    pub contacts: WordSpaces,
}

#[test]
fn a_crash_while_fixed_rows_are_built_reruns_the_migration_on_the_next_open() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<WordsBefore, _>(|database| seed(database, &database.contacts.words, old_words().into_iter().take(100)))?;
    store.crash(opening::<WordsAfter>, CrashPoint::Building, 2)?;
    assert!(store.raw()?.meta()?.last_migration.is_none(), "the crash left the migration unfinished");

    let built = store.with::<WordsAfter, _>(|database| rows(&database.contacts.words))?;
    let expected: Vec<(u32, String)> = old_words().into_iter().take(100).chain(many_words()).collect();
    assert_eq!(built, expected);
    assert_none("the audit after the rerun", &store.audit()?);
    Ok(())
}
