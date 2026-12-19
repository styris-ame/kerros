//! A space moved between `shared` and a tree of its own carries every row and keeps its id, even when cut short
//!
//! It leaves nothing behind in the tree it left, and touches no other space.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use easy_rkyv::{Rkyv, TrustedRkyvImpl};
use kerros::prelude::*;
use kerros::testkit::store::Rows;
use kerros::testkit::world::{NoteKeyV1, NoteV1, OrgKeyV1, Solo, TagKeyV1, dedicated};
use kerros::testkit::{CrashPoint, TempStore, assert_none, env_or, opening};
use kerros::{AliasSpace, Dedicated, NoTx, PersistMode, RkyvSpace, Schema, Slice, SpaceGroup, StoreSpace, encode_key};

type Numbers = StoreSpace<u32, Slice>;
type Notes = RkyvSpace<NoteKeyV1, NoteV1>;
type Tags = StoreSpace<TagKeyV1, Slice>;
type Names = AliasSpace<String, OrgKeyV1>;

fn other_settings() -> Dedicated {
    Dedicated::new(4 * 1024 * 1024).uncompressed().no_filters()
}

/// Every space shared, the moving ones between two that never move
#[derive(SpaceGroup)]
struct Shared {
    before: Numbers,
    notes: Notes,
    tags: Tags,
    names: Names,
    after: Numbers,
}

#[derive(SpaceGroup)]
struct Own {
    before: Numbers,
    #[space(options = dedicated())]
    notes: Notes,
    #[space(options = dedicated())]
    tags: Tags,
    #[space(options = dedicated())]
    names: Names,
    after: Numbers,
}

/// Some moved back, and one in its own tree asking for other settings, which doesn't move it
#[derive(SpaceGroup)]
struct Mixed {
    before: Numbers,
    #[space(options = other_settings())]
    notes: Notes,
    tags: Tags,
    #[space(options = dedicated())]
    names: Names,
    after: Numbers,
}

/// The same reads whatever the schema places each space as
trait Moving: Schema {
    fn spaces(db: &kerros::Database<Self>) -> (&Numbers, &Notes, &Tags, &Names, &Numbers);
}

macro_rules! moving {
    ($($group:ident),*) => {$(
        impl Moving for Solo<$group> {
            fn spaces(db: &kerros::Database<Self>) -> (&Numbers, &Notes, &Tags, &Names, &Numbers) {
                let group = &db.test;
                (&group.before, &group.notes, &group.tags, &group.names, &group.after)
            }
        }
    )*};
}

/// [`Own`] with a space added beside the moves, so the open records something before it moves anything
#[derive(SpaceGroup)]
struct OwnAndAdded {
    before: Numbers,
    #[space(options = dedicated())]
    notes: Notes,
    #[space(options = dedicated())]
    tags: Tags,
    #[space(options = dedicated())]
    names: Names,
    after: Numbers,
    #[space(options = dedicated())]
    added: Numbers,
}

moving!(Shared, Own, Mixed, OwnAndAdded);

/// The rows every space holds: `count` of each, keyed out to their edges, with values of a few hundred bytes
struct Model {
    count: u32,
}

impl Model {
    fn note_key(&self, index: u32) -> NoteKeyV1 {
        NoteKeyV1 {
            contact: index % 7 * (u32::MAX / 6),
            at: u64::from(index) * 0x0101_0101_0101,
        }
    }

    fn note(index: u32) -> NoteV1 {
        NoteV1 {
            text: format!("{index:08}").repeat(1 + index as usize % 40),
        }
    }

    fn tag(index: u32) -> TagKeyV1 {
        TagKeyV1 {
            name: match index {
                0 => String::new(),
                1 => "\0".into(),
                index => format!("{index:x}\u{10FFFF}"),
            },
        }
    }

    fn name(index: u32) -> String {
        format!("{}{index}", "\u{FF}".repeat(index as usize % 3))
    }

    fn org(index: u32) -> OrgKeyV1 {
        OrgKeyV1 {
            id: (index % 65_536) as u16,
        }
    }

    fn numbers(&self) -> impl Iterator<Item = u32> {
        [0, 1, 0xFF, u32::MAX].into_iter()
    }

    fn fill<S: Moving>(&self, db: &kerros::Database<S>) -> Result<()> {
        let (before, notes, tags, names, after) = S::spaces(db);
        let mut written = 0;
        while written < self.count {
            let mut tx = db.write_tx()?;
            for index in written..(written + 2_000).min(self.count) {
                notes.insert(&mut tx, self.note_key(index), Self::note(index))?;
                tags.insert(&mut tx, Self::tag(index), Slice::from(index.to_be_bytes().to_vec()))?;
                names.insert(&mut tx, Self::name(index), Self::org(index))?;
            }
            tx.commit()??;
            written = (written + 2_000).min(self.count);
        }
        let mut tx = db.write_tx()?;
        for number in self.numbers() {
            before.insert(&mut tx, number, Slice::from(&number.to_be_bytes()[..]))?;
            after.insert(&mut tx, number, Slice::from(&number.to_be_bytes()[..]))?;
        }
        tx.commit()??;
        Ok(db.persist(PersistMode::SyncAll)?)
    }

    /// Every row of every space, read through the open store
    fn check<S: Moving>(&self, db: &kerros::Database<S>) -> Result<()> {
        let (before, notes, tags, names, after) = S::spaces(db);
        for (name, space) in [("before", before), ("after", after)] {
            let read: Vec<u32> = space.iter_keys(&NoTx).map(|key| Ok(key?.get())).collect::<Result<_>>()?;
            ensure!(read == self.numbers().collect::<Vec<_>>(), "`{name}` holds {read:?}");
        }
        let mut read = 0;
        for row in notes.iter(&NoTx) {
            let (key, note) = row?;
            let index = (key.get().at / 0x0101_0101_0101) as u32;
            ensure!(key.get() == self.note_key(index), "a note is keyed {:?}", key.get());
            ensure!(note.deserialize_untrusted()? == Self::note(index), "the note {index} doesn't read back");
            read += 1;
        }
        ensure!(read == self.count, "`notes` holds {read} rows, not {}", self.count);
        ensure!(tags.len(&NoTx)? == self.count as usize && names.len(&NoTx)? == self.count as usize, "rows went missing");
        for index in (0..self.count).step_by(1 + self.count as usize / 50) {
            ensure!(tags.get(&NoTx, Self::tag(index))?.as_deref() == Some(&index.to_be_bytes()[..]), "the tag {index}");
            ensure!(names.get(&NoTx, Self::name(index))?.map(|org| org.get()) == Some(Self::org(index)), "the name {index}");
        }
        Ok(())
    }

    /// What each space stores, by its name: every key's body with its value, as stored
    fn stored(&self) -> Result<BTreeMap<&'static str, Rows>> {
        let mut spaces: BTreeMap<&'static str, Rows> = BTreeMap::new();
        let numbers: Rows = self.numbers().map(|number| (number.to_be_bytes().to_vec(), number.to_be_bytes().to_vec())).collect();
        spaces.insert("before", numbers.clone());
        spaces.insert("after", numbers);
        let mut notes = Vec::new();
        let mut tags = Vec::new();
        let mut names = Vec::new();
        for index in 0..self.count {
            notes.push((encode_key(&self.note_key(index)), Rkyv::serialize(&Self::note(index))?.to_vec()));
            tags.push((encode_key(&Self::tag(index)), index.to_be_bytes().to_vec()));
            names.push((Self::name(index).into_bytes(), encode_key(&Self::org(index))));
        }
        for (name, mut rows) in [("notes", notes), ("tags", tags), ("names", names)] {
            rows.sort();
            spaces.insert(name, rows);
        }
        Ok(spaces)
    }
}

/// Checks every tree of the closed store holds exactly what its entries place there, every space has the id it was
/// first given, and the store audits clean
fn check_trees(store: &TempStore, model: &Model, ids: &BTreeMap<String, u16>) -> Result<()> {
    let raw = store.raw()?;
    let meta = raw.meta()?;
    let mut expected: BTreeMap<String, Rows> = BTreeMap::new();
    let mut problems = Vec::new();
    for (name, rows) in model.stored()? {
        let entry = &meta.spaces[&format!("test/{name}")];
        if ids.get(&format!("test/{name}")) != Some(&entry.id) {
            problems.push(format!("`{name}` has the id {}, not the one it was first given", entry.id));
        }
        let scope: Vec<u8> = match entry.tree.as_str() {
            "shared" => entry.id.to_be_bytes().to_vec(),
            _ => Vec::new(),
        };
        let tree = expected.entry(entry.tree.clone()).or_default();
        tree.extend(rows.into_iter().map(|(key, value)| ([&scope[..], &key].concat(), value)));
    }
    for rows in expected.values_mut() {
        rows.sort();
    }
    let stored: BTreeMap<String, Rows> = raw.dump()?.into_iter().filter(|(name, _)| name != "meta").collect();
    for (tree, rows) in &stored {
        match expected.get(tree) {
            Some(expected) if expected == rows => {}
            Some(expected) => {
                problems.push(format!("`{tree}` holds {} rows, not the {} expected, or not them", rows.len(), expected.len()))
            }
            None => problems.push(format!("`{tree}` exists with {} rows, but no space lives in it", rows.len())),
        }
    }
    problems.extend(expected.keys().filter(|tree| !stored.contains_key(*tree)).map(|tree| format!("`{tree}` is missing")));
    problems.extend(raw.audit()?);
    assert_none("the trees", &problems);
    Ok(())
}

fn ids(store: &TempStore) -> Result<BTreeMap<String, u16>> {
    Ok(store.raw()?.meta()?.spaces.into_iter().map(|(name, entry)| (name, entry.id)).collect())
}

/// Opens the store as `S`, checks its rows, closes it, and checks its trees
fn reopen<S: Moving>(store: &TempStore, model: &Model, ids: &BTreeMap<String, u16>) -> Result<()> {
    store.with::<S, _>(|db| model.check(db))?;
    check_trees(store, model, ids)
}

fn moves(count: u32) -> Result<()> {
    let model = Model {
        count,
    };
    let store = TempStore::new()?;
    store.with::<Solo<Shared>, _>(|db| model.fill(db))?;
    let ids = ids(&store)?;
    check_trees(&store, &model, &ids)?;
    reopen::<Solo<Own>>(&store, &model, &ids)?;
    reopen::<Solo<Shared>>(&store, &model, &ids)?;
    reopen::<Solo<Mixed>>(&store, &model, &ids)?;
    reopen::<Solo<Own>>(&store, &model, &ids)?;
    let tree = |store: &TempStore| -> Result<String> { Ok(store.raw()?.meta()?.spaces["test/notes"].tree.clone()) };
    assert_eq!(tree(&store)?, format!("space#{}", ids["test/notes"]), "other settings alone never move a space");
    reopen::<Solo<Mixed>>(&store, &model, &ids)?;
    reopen::<Solo<Shared>>(&store, &model, &ids)
}

#[test]
fn a_space_moved_every_way_between_shared_and_its_own_tree_carries_every_row() -> Result<()> {
    moves(env_or("TESTKIT_MOVE_ROWS", 2_000))
}

#[test]
#[ignore = "stress"]
fn stress_a_space_moved_every_way_past_a_batch_carries_every_row() -> Result<()> {
    moves(env_or("TESTKIT_MOVE_ROWS", 150_000))
}

/// A store whose spaces were written shared, then cut short at `point` moving them to trees of their own, or back when
/// `back`
fn cut_short(model: &Model, point: CrashPoint, hit: u64, back: bool) -> Result<(TempStore, BTreeMap<String, u16>)> {
    let store = TempStore::new()?;
    store.with::<Solo<Shared>, _>(|db| model.fill(db))?;
    let ids = ids(&store)?;
    match back {
        false => store.crash(opening::<Solo<Own>>, point, hit)?,
        true => {
            drop(store.open::<Solo<Own>>()?);
            store.crash(opening::<Solo<Shared>>, point, hit)?
        }
    };
    Ok((store, ids))
}

fn crash_points(count: u32, points: &[(CrashPoint, u64)]) -> Result<()> {
    let model = Model {
        count,
    };
    for &(point, hit) in points {
        for back in [false, true] {
            // Opened again as it was being moved to, the move finishes
            let (store, ids) = cut_short(&model, point, hit, back)?;
            match back {
                false => reopen::<Solo<Own>>(&store, &model, &ids)?,
                true => reopen::<Solo<Shared>>(&store, &model, &ids)?,
            }

            // Opened again as it was before, the move is undone or reversed
            let (store, ids) = cut_short(&model, point, hit, back)?;
            match back {
                false => reopen::<Solo<Shared>>(&store, &model, &ids)?,
                true => reopen::<Solo<Own>>(&store, &model, &ids)?,
            }
        }
    }
    Ok(())
}

#[test]
fn a_move_cut_short_anywhere_finishes_or_reverses_on_the_next_open_with_every_row() -> Result<()> {
    let points = [
        (CrashPoint::Copied, 1),
        (CrashPoint::Copied, 3),
        (CrashPoint::Committed, 2),
        (CrashPoint::Synced, 1),
        (CrashPoint::Synced, 3),
    ];
    crash_points(env_or("TESTKIT_MOVE_ROWS", 500), &points)
}

#[test]
#[ignore = "stress"]
fn stress_a_move_cut_short_between_batches_finishes_or_reverses_on_the_next_open() -> Result<()> {
    crash_points(env_or("TESTKIT_MOVE_ROWS", 150_000), &[(CrashPoint::Copying, 1), (CrashPoint::Copied, 2)])
}

#[test]
fn a_move_beside_a_new_space_cut_short_once_the_new_one_is_recorded_finishes_on_the_next_open() -> Result<()> {
    let model = Model {
        count: env_or("TESTKIT_MOVE_ROWS", 500),
    };
    for (point, hit) in [(CrashPoint::Staged, 1), (CrashPoint::Copied, 2), (CrashPoint::Synced, 3)] {
        let store = TempStore::new()?;
        store.with::<Solo<Shared>, _>(|db| model.fill(db))?;
        let mut expected = ids(&store)?;
        store.crash(opening::<Solo<OwnAndAdded>>, point, hit)?;
        let added = store.raw()?.meta()?.spaces.get("test/added").map(|entry| entry.id);
        assert!(added.is_some(), "{point:?}: the new space was recorded before anything moved");
        expected.insert("test/added".into(), added.unwrap_or_default());

        // Opened again as it was being moved to, everything carries over and the new space is there, empty
        store.with::<Solo<OwnAndAdded>, _>(|db| {
            model.check(db)?;
            ensure!(db.test.added.is_empty(&kerros::NoTx)?, "the new space starts empty");
            Ok(())
        })?;
        assert_eq!(ids(&store)?, expected, "{point:?}: every space keeps its id, the new one the one it was given");
        assert_none("the audit", &store.audit()?);
    }
    Ok(())
}
