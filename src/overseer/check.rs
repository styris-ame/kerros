//! A check of every stored key, and raw access to every part of every space through the caller's transaction.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use anyhow::{Context, Result, anyhow, ensure};
use fjall::{OptimisticTxDatabase, OptimisticWriteTx, Slice, Snapshot};

use super::codec::{KeyRead, ReadContext, ValueRead};
use super::{Admitted, Catalog, Overseer, Registration};
use crate::meta::{META_KEYSPACE, SHARED_TREE};
use crate::space::RawSpace;
use crate::{Readable, shown_bytes};

/// The most failures [`Overseer::check_stored_keys`] lists. It counts the rest.
const LISTED_FAILURES: usize = 50;

impl Overseer {
    /// Checks every stored key of every space, an alias's values included, and returns the rows checked per space by
    /// `namespace/name`. A key fails unless:
    ///
    /// - its key type decodes it and writes it back as exactly the stored bytes
    /// - it starts with every prefix `#[derive(SpaceKey)]` generates for it
    /// - it makes the same round trip through the codec Overseer edits keys with, which is reported apart
    ///
    /// Search indexes and a blob space's chunks and holds aren't checked.
    ///
    /// # Errors
    ///
    /// Will return `Err` if a key fails, a keyspace is outside the store's layout, the store holds no rows, the
    /// database is closing, or an IO error occurs.
    pub fn check_stored_keys(&self) -> Result<BTreeMap<String, u64>> {
        let live = self.live()?;
        check_stored_keys(&live.database, &live.catalog)
    }

    /// Every row of the part `name` of any space, like `files/files.holds`, in order. Each key is as the space reads it,
    /// without the id the part stores before it in `shared`.
    pub fn part_rows(&self, tx: &impl Readable, name: &str) -> Result<Vec<(Vec<u8>, Slice)>> {
        self.with_part(name, |part| part_rows(part, tx))
    }

    /// Removes the row under `key` from the part `name` through `tx`, leaving whatever else its space keeps with it as
    /// it was, the way a bug might
    pub fn remove_part_row(&self, tx: &mut OptimisticWriteTx, name: &str, key: &[u8]) -> Result<()> {
        self.with_part(name, |part| {
            part.remove(tx, key);
            Ok(())
        })
    }

    fn live(&self) -> Result<Admitted> {
        self.admit().map_err(|_| anyhow!("The database is closing, so Overseer can't reach it"))
    }

    /// Runs `use_part` on the part `name` while the request is counted on the closing gate
    fn with_part<R>(&self, name: &str, use_part: impl FnOnce(&RawSpace) -> Result<R>) -> Result<R> {
        use_part(part(&self.live()?.catalog, name)?)
    }
}

/// The part of a space with the full name `name`
fn part<'a>(catalog: &'a Catalog, name: &str) -> Result<&'a RawSpace> {
    let mut parts = catalog.parts().map(|(_, part)| part);
    parts.find(|part| part.name() == name).ok_or_else(|| anyhow!("No space has a part named '{name}'"))
}

fn part_rows(part: &RawSpace, tx: &impl Readable) -> Result<Vec<(Vec<u8>, Slice)>> {
    part.scan(tx, &[])
        .map(|guard| {
            let (key, value) = guard.into_inner()?;
            Ok((part.body(&key).to_vec(), value))
        })
        .collect()
}

fn check_stored_keys(database: &OptimisticTxDatabase, catalog: &Catalog) -> Result<BTreeMap<String, u64>> {
    let trees: HashSet<&str> = catalog.parts().map(|(_, part)| part.tree()).chain([META_KEYSPACE, SHARED_TREE]).collect();
    let unowned: Vec<String> = database
        .list_keyspace_names()
        .iter()
        .map(|name| str::to_owned(name))
        .filter(|name| !trees.contains(name.as_str()))
        .collect();
    ensure!(unowned.is_empty(), "No space lives in the keyspaces {unowned:?}, so their keys can't be checked");

    let snapshot = database.read_tx();
    let mut failures = Failures::default();
    let mut checked = BTreeMap::new();
    for entry in &catalog.spaces {
        let space = &entry.space;
        let mut rows_checked = 0;
        for rows in &space.rows {
            for guard in rows.scan(&snapshot, &[]) {
                let row = match space.kind.is_alias() {
                    true => guard.into_inner().map(|(key, value)| (key, Some(value))),
                    false => guard.key().map(|key| (key, None)),
                };
                let (stored, value) = row.with_context(|| format!("Reading the rows of {}", entry.id))?;
                let key = rows.body(&stored);
                rows_checked += 1;

                let key_type = space.types.key.name;
                failures.add(key_problems(space, key), || format!("{} key {} ({key_type})", entry.id, shown_bytes(key)));
                if let Some(value) = value {
                    let value_type = space.types.value.map_or("", |slot| slot.name);
                    let at = || format!("{} key {}, value {} ({value_type})", entry.id, shown_bytes(key), shown_bytes(&value));
                    failures.add(alias_value_problems(space, &snapshot, key, &value), at);
                }
            }
        }
        checked.insert(entry.id.to_string(), rows_checked);
    }
    failures.into_result()?;
    ensure!(checked.values().any(|&rows| rows > 0), "The store holds no rows in any space, so no key was checked");
    Ok(checked)
}

/// Every failure found, the first [`LISTED_FAILURES`] each with where it was found
#[derive(Default)]
struct Failures {
    listed: Vec<String>,
    count: u64,
}

impl Failures {
    fn add(&mut self, problems: Vec<KeyProblem>, at: impl Fn() -> String) {
        for problem in problems {
            self.count += 1;
            if self.listed.len() < LISTED_FAILURES {
                self.listed.push(format!("{}: {problem}", at()));
            }
        }
    }

    fn into_result(mut self) -> Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        let unlisted = self.count - self.listed.len() as u64;
        if unlisted > 0 {
            self.listed.push(format!("and {unlisted} more"));
        }
        Err(anyhow!("Stored key check failures ({}):\n{}", self.count, self.listed.join("\n")))
    }
}

/// Why a stored key fails [`Overseer::check_stored_keys`]
#[derive(Debug, PartialEq)]
pub(crate) enum KeyProblem {
    Encoding(String),
    Prefix(Vec<u8>),
    Overseer(String),
}

impl fmt::Display for KeyProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encoding(problem) => write!(f, "the key type {problem}"),
            Self::Prefix(prefix) => write!(f, "the generated prefix {} isn't a byte prefix of it", shown_bytes(prefix)),
            Self::Overseer(problem) => write!(f, "Overseer's key codec {problem}"),
        }
    }
}

/// What's wrong with `key`, a key stored without the space's id
fn key_problems(space: &Registration, key: &[u8]) -> Vec<KeyProblem> {
    let mut problems = encoding_problems(key, |prefixes| space.codec.reencode_key(key, prefixes));
    let overseer = match space.codec.read_key(key) {
        KeyRead::Decoded(value) => space.codec.encode_key(&value),
        KeyRead::Undecodable(error) => Err(anyhow!(error)),
    };
    problems.extend(write_back_problem(overseer, key).map(KeyProblem::Overseer));
    problems
}

/// What's wrong with `value`, an alias's value under `key`, which is a key of the alias's target as the target stores it
fn alias_value_problems(space: &Registration, snapshot: &Snapshot, key: &[u8], value: &[u8]) -> Vec<KeyProblem> {
    let mut problems = encoding_problems(value, |prefixes| space.codec.reencode_target(value, prefixes));
    let context = ReadContext {
        snapshot,
        max_holds: 0,
        decode: true,
    };
    let overseer = match space.codec.read_value(&context, key, value).map(|row| row.value) {
        Ok(ValueRead::Decoded(read)) => space.codec.encode_value(&read),
        Ok(ValueRead::Corrupt(error)) => Err(anyhow!(error)),
        Ok(ValueRead::Unread) => Err(anyhow!("didn't decode it")),
        Err(error) => Err(error.into()),
    };
    problems.extend(write_back_problem(overseer, value).map(KeyProblem::Overseer));
    problems
}

/// What's wrong with `body`, a stored key, given what `reencode` makes of it: the bytes its type writes it back as,
/// after handing every prefix it generates to the closure it's given
pub(crate) fn encoding_problems(body: &[u8], reencode: impl FnOnce(&mut dyn FnMut(&[u8])) -> Result<Vec<u8>>) -> Vec<KeyProblem> {
    let mut prefixes = Vec::new();
    let written = reencode(&mut |prefix| prefixes.push(prefix.to_vec()));
    // Checked against the key they were made from, so a key that writes back differently is only reported once
    let bad_prefixes = match &written {
        Ok(written) => prefixes.into_iter().filter(|prefix| !written.starts_with(prefix)).collect(),
        Err(_) => Vec::new(),
    };
    let encoding = write_back_problem(written, body).map(KeyProblem::Encoding);
    encoding.into_iter().chain(bad_prefixes.into_iter().map(KeyProblem::Prefix)).collect()
}

/// What went wrong decoding `stored` and writing it back as `written`, if anything
fn write_back_problem(written: Result<Vec<u8>>, stored: &[u8]) -> Option<String> {
    match written {
        Ok(written) if written == stored => None,
        Ok(written) => Some(format!("writes it back as {}", shown_bytes(&written))),
        Err(error) => Some(format!("can't read it: {error:#}")),
    }
}

#[cfg(test)]
mod tests {
    use fjall::{KeyspaceCreateOptions, Slice};
    use migrateable::HashedTypeDef;

    use super::*;
    use crate::__private::StageGroup;
    use crate::database::{SpaceGroup, StageSpace, open_test};
    use crate::prelude::*;
    use crate::{
        AliasSpace, BlobOptions, BlobWriteTx, ChunkSize, Database, DatabaseConfig, Dedicated, LargeBlobSpace, NoTx, Placement,
        RkyvSpace, SpaceKey, StoreSpace, encode_key,
    };

    #[derive(
        storekey::Encode,
        storekey::BorrowDecode,
        crate::SpaceKey,
        HashedTypeDef,
        zerompk::ToMessagePack,
        zerompk::FromMessagePack,
        specta::Type,
        Clone,
        Debug,
        PartialEq,
    )]
    struct Note {
        owner: u32,
        kind: String,
        at: u64,
    }

    fn note(owner: u32, kind: &str, at: u64) -> Note {
        Note {
            owner,
            kind: kind.to_owned(),
            at,
        }
    }

    /// Its own decoding caps it at 100, so a larger stored value writes back as other bytes
    #[derive(
        storekey::Encode, crate::SpaceKey, HashedTypeDef, zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type,
    )]
    struct Capped {
        n: u8,
    }

    impl<'de> storekey::BorrowDecode<'de> for Capped {
        fn borrow_decode(r: &mut storekey::BorrowReader<'de>) -> Result<Self, storekey::DecodeError> {
            Ok(Self {
                n: r.read_u8()?.min(100),
            })
        }
    }

    /// Overseer shows it halved, so an odd one writes back from Overseer's value as other bytes
    #[derive(storekey::Encode, storekey::BorrowDecode, crate::SpaceKey, HashedTypeDef, specta::Type)]
    struct Halved {
        n: u32,
    }

    impl zerompk::ToMessagePack for Halved {
        fn write<W: zerompk::Write>(&self, writer: &mut W) -> zerompk::Result<()> {
            writer.write_u32(self.n / 2)
        }
    }

    impl<'a> zerompk::FromMessagePack<'a> for Halved {
        fn read<R: zerompk::Read<'a>>(reader: &mut R) -> zerompk::Result<Self> {
            Ok(Self {
                n: reader.read_u32()?,
            })
        }
    }

    /// Its hand-written `Key` hands out a prefix no key of it starts with
    #[derive(
        storekey::Encode, storekey::BorrowDecode, HashedTypeDef, zerompk::ToMessagePack, zerompk::FromMessagePack, specta::Type,
    )]
    struct BadPrefix {
        n: u32,
    }

    impl crate::Key for BadPrefix {
        type Borrowed<'a> = Self;

        fn leading_prefixes(&self, mut f: impl FnMut(&[u8])) {
            f(&[0xff]);
        }
    }

    fn open<T>(declare: impl Fn(&mut SpaceGroup) -> Result<T>) -> Result<(Database<T>, tempfile::TempDir)> {
        let dir = tempfile::tempdir()?;
        let db = open_test(DatabaseConfig::new(dir.path()), declare)?;
        Ok((db, dir))
    }

    fn empty() -> Slice {
        Slice::from(Vec::new())
    }

    #[derive(crate::SpaceGroup)]
    struct Seeded {
        notes: StoreSpace<Note, Slice>,
        names: AliasSpace<String, Note>,
        counts: RkyvSpace<Note, u32>,
        refs: AliasSpace<Note, Note>,
        #[space(options = Dedicated::new(1024 * 1024).blob(BlobOptions::default()))]
        blobs: LargeBlobSpace<[u8; 16]>,
    }

    /// A store with rows in a space of every kind with keys: store, rkyv, blob and alias, with keys of both kinds
    fn seeded() -> Result<(Database<Seeded>, tempfile::TempDir)> {
        let (db, dir) = open(Seeded::stage)?;
        let spaces = &*db;
        let staged = spaces.blobs.stage(b"blob", ChunkSize::MIN)?;
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        for (at, key) in [note(1, "", 0), note(1, "a\0b", u64::MAX), note(u32::MAX, "\u{ff}", 7)].into_iter().enumerate() {
            spaces.notes.insert(&mut tx, &key, empty())?;
            spaces.names.insert(&mut tx, format!("name {at}"), &key)?;
            spaces.counts.insert(&mut tx, &key, &(at as u32))?;
            spaces.refs.insert(&mut tx, &key, &note(2, "target", at as u64))?;
        }
        spaces.blobs.commit(&mut tx, [7; 16], &staged)?;
        tx.commit()??;
        Ok((db, dir))
    }

    /// The registration of the space named `name`, and its rows as Overseer reads them, without the space's id
    fn stored_rows<'a, T>(db: &'a Database<T>, name: &str) -> Result<(&'a Registration, Vec<(Slice, Slice)>)> {
        let entry = db.catalog().spaces.iter().find(|entry| entry.id.name == name).expect("the space is registered");
        let part = &entry.space.rows[0];
        let rows = part
            .scan(&db.read_tx(), &[])
            .map(|guard| {
                let (stored, value) = guard.into_inner()?;
                Ok((Slice::from(part.body(&stored)), value))
            })
            .collect::<fjall::Result<_>>()?;
        Ok((&entry.space, rows))
    }

    fn checked<T>(db: &Database<T>) -> Result<BTreeMap<String, u64>> {
        check_stored_keys(db.fjall(), db.catalog())
    }

    fn error_of<T>(db: &Database<T>) -> String {
        format!("{:#}", checked(db).expect_err("the check fails"))
    }

    #[test]
    fn rows_of_every_kind_of_space_pass_and_each_space_is_counted() -> Result<()> {
        let (db, _dir) = seeded()?;
        let expected = [("test/blobs", 1), ("test/counts", 3), ("test/names", 3), ("test/notes", 3), ("test/refs", 3)];
        assert_eq!(checked(&db)?, expected.map(|(space, rows)| (space.to_owned(), rows)).into());
        Ok(())
    }

    #[test]
    fn a_part_hands_out_its_rows_without_its_id_and_removes_one() -> Result<()> {
        let (db, _dir) = seeded()?;
        let catalog = db.catalog();
        assert!(part_rows(part(catalog, "test/blobs.staging")?, &NoTx)?.is_empty(), "a committed blob is out of staging");
        let manifests = part(catalog, "test/blobs.manifests")?;
        let rows = part_rows(manifests, &NoTx)?;
        assert_eq!(rows.len(), 1, "one blob is stored");
        assert!(rows[0].0.ends_with(&[7; 16]), "its key ends with the blob's");

        let mut tx = db.write_tx()?;
        manifests.remove(&mut tx, &rows[0].0);
        tx.commit()??;
        assert!(part_rows(manifests, &NoTx)?.is_empty(), "the row is gone");
        assert!(part_rows(part(catalog, "test/blobs.chunks")?, &NoTx)?.len() == 1, "the chunks are left as they were");
        let error = part(catalog, "test/none").err().expect("no part has that name");
        assert_eq!(error.to_string(), "No space has a part named 'test/none'");
        Ok(())
    }

    #[test]
    fn a_store_without_rows_fails_having_checked_nothing() -> Result<()> {
        let (db, _dir) = open(|group| StoreSpace::<u32, Slice>::stage(group, "numbers", Placement::Shared))?;
        let error = error_of(&db);
        assert_eq!(error, "The store holds no rows in any space, so no key was checked");
        Ok(())
    }

    #[test]
    fn a_keyspace_no_space_owns_fails() -> Result<()> {
        let (db, _dir) = seeded()?;
        db.fjall().keyspace("stray", KeyspaceCreateOptions::default)?;
        assert_eq!(error_of(&db), "No space lives in the keyspaces [\"stray\"], so their keys can't be checked");
        Ok(())
    }

    #[test]
    fn keys_and_alias_values_are_stored_as_their_encoding_alone() -> Result<()> {
        let (db, _dir) = seeded()?;
        let (_, rows) = stored_rows(&db, "counts")?;
        let keys: Vec<SpaceKey<Note>> = db.counts.iter_keys(&NoTx).collect::<Result<_, _>>()?;
        assert_eq!(keys.len(), rows.len());
        for (key, (stored, _)) in keys.iter().zip(&rows) {
            assert_eq!(**stored, encode_key(&key.get()));
        }

        let (_, rows) = stored_rows(&db, "refs")?;
        for (at, (_, value)) in rows.iter().enumerate() {
            assert_eq!(**value, encode_key(&note(2, "target", at as u64)));
        }

        let (_, rows) = stored_rows(&db, "blobs")?;
        assert_eq!(rows[0].0, Slice::from(&[7; 16][..]));
        Ok(())
    }

    #[test]
    fn a_key_its_type_writes_back_differently_fails_on_both_codecs() -> Result<()> {
        let (db, _dir) = open(|group| {
            let keys = StoreSpace::<Capped, Slice>::stage(group, "capped", Placement::Shared)?;
            Ok((keys, AliasSpace::<u8, Capped>::stage(group, "refs", Placement::Shared)?))
        })?;
        let mut tx = db.write_tx()?;
        for n in [100, 200] {
            db.0.insert(
                &mut tx,
                Capped {
                    n,
                },
                empty(),
            )?;
            db.1.insert(
                &mut tx,
                n,
                Capped {
                    n,
                },
            )?;
        }
        tx.commit()??;

        let (space, rows) = stored_rows(&db, "capped")?;
        let both = [
            KeyProblem::Encoding("writes it back as 64".to_owned()),
            KeyProblem::Overseer("writes it back as 64".to_owned()),
        ];
        assert_eq!(key_problems(space, &rows[0].0), Vec::new());
        assert_eq!(key_problems(space, &rows[1].0), both);

        let (space, rows) = stored_rows(&db, "refs")?;
        let snapshot = db.read_tx();
        assert_eq!(alias_value_problems(space, &snapshot, &rows[0].0, &rows[0].1), Vec::new());
        assert_eq!(alias_value_problems(space, &snapshot, &rows[1].0, &rows[1].1), both);
        let error = error_of(&db);
        let capped = std::any::type_name::<Capped>();
        assert!(
            error.contains(&format!("test/refs key c8, value c8 ({capped}): the key type writes it back as 64")),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn a_key_only_overseer_writes_back_differently_fails_apart() -> Result<()> {
        let (db, _dir) = open(|group| StoreSpace::<Halved, Slice>::stage(group, "halved", Placement::Shared))?;
        let mut tx = db.write_tx()?;
        for n in [0, 3] {
            db.insert(
                &mut tx,
                Halved {
                    n,
                },
                empty(),
            )?;
        }
        tx.commit()??;

        let (space, rows) = stored_rows(&db, "halved")?;
        assert_eq!(key_problems(space, &rows[0].0), Vec::new());
        assert_eq!(key_problems(space, &rows[1].0), [KeyProblem::Overseer("writes it back as 00000001".to_owned())]);
        let error = error_of(&db);
        let line = format!(
            "test/halved key 00000003 ({}): Overseer's key codec writes it back as 00000001",
            std::any::type_name::<Halved>()
        );
        assert!(error.contains(&line), "{error}");
        Ok(())
    }

    #[test]
    fn a_generated_prefix_the_key_doesnt_start_with_fails() -> Result<()> {
        let (db, _dir) = open(|group| StoreSpace::<BadPrefix, Slice>::stage(group, "bad", Placement::Shared))?;
        let mut tx = db.write_tx()?;
        db.insert(
            &mut tx,
            BadPrefix {
                n: 1,
            },
            empty(),
        )?;
        tx.commit()??;

        let (space, rows) = stored_rows(&db, "bad")?;
        assert_eq!(key_problems(space, &rows[0].0), [KeyProblem::Prefix(vec![0xff])]);
        Ok(())
    }

    #[test]
    fn a_space_whose_keys_all_fail_to_decode_fails_and_the_listing_stops() -> Result<()> {
        let (db, _dir) = open(|group| StoreSpace::<u32, Slice>::stage(group, "numbers", Placement::Shared))?;
        let (space, _) = stored_rows(&db, "numbers")?;
        let mut tx = db.write_tx()?;
        for n in 0..LISTED_FAILURES as u32 {
            space.rows[0].insert(&mut tx, &[&n.to_be_bytes()[..], &[0]].concat(), empty())?;
        }
        tx.commit()??;

        let problems = key_problems(space, &[0, 0, 0, 0, 0]);
        assert!(matches!(&problems[..], [KeyProblem::Encoding(_), KeyProblem::Overseer(_)]), "{problems:?}");
        let error = error_of(&db);
        let failed = 2 * LISTED_FAILURES;
        assert!(
            error.starts_with(&format!("Stored key check failures ({failed}):\ntest/numbers key 0000000000 (u32): ")),
            "{error}"
        );
        assert!(error.ends_with(&format!("and {} more", failed - LISTED_FAILURES)), "{error}");
        Ok(())
    }
}
