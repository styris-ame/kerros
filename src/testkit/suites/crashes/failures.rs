//! 4.5's last row: a builder that returns an error, a conversion that fails and a `Collision::Fail` that's hit each fail
//! the open naming the migration, target, source and key, commit nothing, fail again on the same ids each retry, and
//! leave the next open with fixed code or fixed data to rerun from scratch

use anyhow::{Context, Result, ensure};
use kerros::testkit::recovery::{Side, Snapshot};
use kerros::testkit::{Identity, assert_none};

use super::*;

/// The ids the failed attempt on `store` reserved
fn reserved(store: &TempStore) -> Result<Vec<(u16, String)>> {
    let (_, ids) = store.raw()?.meta()?.in_progress.context("the failed attempt left nothing reserved")?;
    Ok(ids)
}

/// Runs `shape`'s broken build `retries` times, each failing with `message` and leaving the store exactly at the
/// migration before with the same ids reserved, then the fixed build, which has to rerun to the store an open with no
/// crash or failure leaves
fn fails_the_same_each_retry(shape: &Shape, message: &str, retries: usize) -> Result<()> {
    let broken = shape.broken.expect("the shape has a broken builder");
    let recovery = shape.recovery()?;
    let store = recovery.store()?;
    let first = recovery.before().next_space_id.unwrap_or(0);
    let mut ids = None;
    for attempt in 1..=retries {
        let error = format!("{:#}", broken(&store).err().context("the broken build ran")?);
        assert_eq!(error, message, "{}, attempt {attempt}", shape.name);
        assert_eq!(recovery.side(&store)?, Side::Before, "{}, attempt {attempt}", shape.name);
        let now = reserved(&store)?;
        ensure!(now.iter().all(|(id, _)| u32::from(*id) >= first), "{}: the attempt reserved ids in use: {now:?}", shape.name);
        match &ids {
            None => ids = Some(now),
            Some(ids) => {
                assert_eq!(&now, ids, "{}, attempt {attempt}: a retry reserves the ids the last handed back", shape.name)
            }
        }
    }
    recovery.finish(&store)
}

/// The key of the note `at` of `contact`, as an error shows it
fn note_key(contact: u32, at: u64) -> String {
    format!("{contact:08x}{at:016x}")
}

#[test]
fn a_split_whose_builder_fails_commits_nothing_and_fails_on_the_same_ids_each_retry() -> Result<()> {
    let key = note_key(BROKEN_AT, 0);
    let message = format!(
        "migration `SplitNotesBroken`, building `inbox/first` from `inbox/notes`, at the key {key}: contact {BROKEN_AT} breaks \
         the builder"
    );
    fails_the_same_each_retry(&SPLIT, &message, 3)
}

#[test]
fn a_fold_whose_builder_fails_commits_nothing_and_fails_on_the_same_ids_each_retry() -> Result<()> {
    let message = format!(
        "migration `FoldPinsBroken`, building `people/users` from `people/users`, at the key {:08x}: user 18000 breaks the \
         builder",
        18_000
    );
    fails_the_same_each_retry(&FOLD, &message, 3)
}

#[test]
fn dedicated_targets_whose_builder_fails_commit_nothing_and_fail_on_the_same_ids_each_retry() -> Result<()> {
    let key = note_key(BROKEN_AT, 0);
    let message = format!(
        "migration `PinEntriesBroken`, building `journal/pinned` from `journal/entries`, at the key {key}: contact \
         {BROKEN_AT} breaks the builder"
    );
    fails_the_same_each_retry(&DEDICATED, &message, 3)
}

#[test]
fn a_collision_under_fail_commits_nothing_and_fails_on_the_same_ids_each_retry() -> Result<()> {
    let key = format!("{}00", hex::encode("tag 10000"));
    let message = format!(
        "migration `MergeTagsFailing`, building `tagging/tags` from `tagging/labels`, at the key {key}: `tagging/tags` \
         already has the key {key}, and its rule is `Collision::Fail`"
    );
    fails_the_same_each_retry(&MERGE, &message, 3)
}

// A conversion that fails on a row, fixed in the data by the release before

#[derive(SpaceGroup)]
pub struct Diary {
    pub notes: NotesV2,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch])]
pub struct ConvertBefore {
    pub diary: Diary,
}

/// Every note counts its words, which fails on an empty one
#[derive(Migration)]
#[migration(group = diary)]
pub struct CountWords {
    #[migration(via = TryFrom)]
    notes: Change<NotesV2, NotesV3>,
}

#[derive(SpaceGroup)]
pub struct CountedDiary {
    pub notes: NotesV3,
}

#[derive(Schema)]
#[schema(migrations = [DropScratch, CountWords])]
pub struct ConvertAfter {
    pub diary: CountedDiary,
}

/// The note the conversion fails on, past several batches
const EMPTY: (u32, u64) = (250, 3);

fn diary() -> Vec<(NoteKeyV1, NoteV2)> {
    notes(300, 100)
        .into_iter()
        .map(|(key, mut note)| {
            if (key.contact, key.at) == EMPTY {
                note.text.clear();
            }
            (key, note)
        })
        .collect()
}

/// A conversion failing on a row fails every start the same way, on the same ids. The release before opens the store
/// as it was, throwing the attempt away and handing its ids back, the row is fixed there, and the next start converts
/// every row under the very id the attempts had.
#[test]
fn a_failed_conversion_commits_nothing_until_the_row_is_fixed_and_then_takes_the_ids_it_handed_back() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<ConvertBefore, _>(|database| seed(database, &database.diary.notes, diary()).map(drop))?;
    let before = Snapshot::of(&store.raw()?)?;
    let message = format!(
        "migration `CountWords`, building `diary/notes` from `diary/notes`, at the key {}: A note can't be empty",
        note_key(EMPTY.0, EMPTY.1)
    );
    let mut ids = None;
    for attempt in 1..=3 {
        let error = format!("{:#}", store.open::<ConvertAfter>().err().context("the conversion ran")?);
        assert_eq!(error, message, "attempt {attempt}");
        let now = Snapshot::of(&store.raw()?)?;
        assert_eq!((&now.last, &now.entries, &now.rows), (&before.last, &before.entries, &before.rows), "attempt {attempt}");
        let reserved = reserved(&store)?;
        assert_eq!(reserved.iter().map(|(id, _)| u32::from(*id)).collect::<Vec<_>>(), [before.next_space_id.unwrap_or(0)]);
        match &ids {
            None => ids = Some(reserved),
            Some(ids) => assert_eq!(&reserved, ids, "attempt {attempt}"),
        }
    }

    store.with::<ConvertBefore, _>(|database| {
        let mut tx = database.write_tx()?;
        let (contact, at) = EMPTY;
        database.diary.notes.remove(
            &mut tx,
            NoteKeyV1 {
                contact,
                at,
            },
        );
        tx.commit()??;
        Ok(())
    })?;
    let raw = store.raw()?;
    let meta = raw.meta()?;
    assert_eq!(meta.in_progress, None, "the release before threw the attempt away");
    assert_eq!(meta.next_space_id, before.next_space_id, "and handed its id back");
    assert_none("the audit after the release before", &raw.audit()?);
    drop(raw);

    drop(store.open::<ConvertAfter>()?);
    let raw = store.raw()?;
    let converted = diary().into_iter().filter(|(key, _)| (key.contact, key.at) != EMPTY).map(|(key, note)| {
        let words = note.text.split_whitespace().count() as u32;
        (
            key,
            NoteV3 {
                text: note.text,
                pinned: note.pinned,
                words,
            },
        )
    });
    raw.assert_rows::<NotesV3>("diary/notes", converted)?;
    let meta = raw.meta()?;
    assert_eq!(u32::from(meta.spaces["diary/notes"].id), before.next_space_id.unwrap_or(0), "the id handed back is taken");
    let identity = kerros::__private::migrateable::fold_hashes(CountWords::DECLARATION.hash, &[DropScratch::IDENTITY]);
    let last = meta.last_migration.map(|last| (last.identity, last.name, last.count));
    assert_eq!(last, Some((identity, "CountWords".to_owned(), 1)));
    assert_none("the audit", &raw.audit()?);
    Ok(())
}
