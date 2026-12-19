//! Space groups and schemas: what the derives stage, and what an open checks the store against

#![allow(dead_code, reason = "most groups are only opened, to see what the open does with them")]

use std::path::Path;

use anyhow::Result;
use easy_rkyv::TrustedRkyvImpl;
use kerros::__private::StageGroup;
use kerros::prelude::*;
use kerros::{
    BlobOptions, BlobWriteTx, ChunkSize, Database, DatabaseConfig, Dedicated, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace,
    NoTx, PersistMode, Placement, RkyvSpace, Schema, SearchSpace, Slice, SpaceDecl, SpaceGroup, SpaceType, StoreSpace, Variant,
};

/// A schema of the one group `test`
#[derive(Schema)]
#[schema(migrations = [])]
struct Test<G> {
    test: G,
}

/// Opens the store at `dir` as the group `G`
fn open<G>(dir: &Path) -> Result<Database<Test<G>>>
where
    Test<G>: Schema,
{
    Database::open(DatabaseConfig::new(dir))
}

fn error<G>(dir: &Path) -> String
where
    Test<G>: Schema,
{
    format!("{:#}", open::<G>(dir).err().expect("the open fails"))
}

fn chunks() -> Dedicated {
    Dedicated::new(1024 * 1024).blob(BlobOptions::default())
}

fn bytes(number: u32) -> Slice {
    Slice::from(&number.to_be_bytes()[..])
}

/// Every key of a `u32` store space, in order
fn keys(space: &impl ReadSpace<Key = u32>) -> Vec<u32> {
    space.iter_keys(&NoTx).map(|key| key.unwrap().get()).collect()
}

fn insert<S>(db: &Database<S>, space: &StoreSpace<u32, Slice>, numbers: impl IntoIterator<Item = u32>) -> Result<()> {
    let handle = db.handle();
    let mut tx = handle.write_tx()?;
    for number in numbers {
        space.insert(&mut tx, number, bytes(number))?;
    }
    tx.commit()??;
    handle.persist(PersistMode::SyncAll)?;
    Ok(())
}

/// The trees of the store at `dir`, without the meta keyspace, as fjall sees them with the store closed
fn trees(dir: &Path) -> Result<Vec<String>> {
    let db = fjall::OptimisticTxDatabase::builder(dir).open()?;
    let mut names: Vec<String> = db.list_keyspace_names().iter().map(ToString::to_string).collect();
    names.retain(|name| name != "meta");
    names.sort();
    Ok(names)
}

#[derive(SpaceGroup)]
struct Notes {
    notes: StoreSpace<u32, Slice>,
}

#[derive(SpaceGroup)]
struct Store {
    #[space(name = "by_name")]
    names: StoreSpace<u32, Slice>,
    #[space(options = Dedicated::new(2 * 1024 * 1024).uncompressed().no_filters())]
    counts: RkyvSpace<u32, u32>,
    #[space(options = chunks())]
    blobs: LargeBlobSpace<[u8; 16]>,
}

/// `Store` with `by_name` out of `shared`, `counts` back in it, and the chunks asking for other settings
#[derive(SpaceGroup)]
struct Moved {
    #[space(name = "by_name", options = Dedicated::new(4 * 1024 * 1024))]
    names: StoreSpace<u32, Slice>,
    #[space(options = Placement::Shared)]
    counts: RkyvSpace<u32, u32>,
    #[space(options = chunks().fifo(1 << 30))]
    blobs: LargeBlobSpace<[u8; 16]>,
}

#[test]
fn each_field_stages_under_its_name_with_its_options() -> Result<()> {
    let dir = tempfile::tempdir()?;
    {
        let db = open::<Store>(dir.path())?;
        let spaces = &db.test;
        let staged = spaces.blobs.stage(b"blob", ChunkSize::MIN)?;
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        spaces.names.insert(&mut tx, 1, bytes(1))?;
        spaces.counts.insert(&mut tx, 2, 20u32)?;
        spaces.blobs.commit(&mut tx, [3; 16], &staged)?;
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
    }
    // Ids go in staging order, `by_name` 0, `counts` 1, then the blobs' manifests, chunks and staging 2 to 4
    assert_eq!(trees(dir.path())?, ["shared", "space#1", "space#3"]);

    // A placement that changed moves the space, either way, and other settings of a dedicated space only warn
    {
        let db = open::<Moved>(dir.path())?;
        let spaces = &db.test;
        assert_eq!(keys(&spaces.names), [1]);
        assert_eq!(spaces.counts.get(&NoTx, 2)?.expect("the count is stored").deserialize()?, 20);
        assert_eq!(spaces.blobs.read_all(&NoTx, [3; 16])?.as_deref(), Some(&b"blob"[..]));
    }
    assert_eq!(trees(dir.path())?, ["shared", "space#0", "space#3"]);
    Ok(())
}

#[derive(SpaceGroup)]
struct Memos {
    memos: StoreSpace<u32, Slice>,
}

#[test]
fn a_renamed_field_fails_the_open_and_keeps_its_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open::<Notes>(dir.path())?;
    insert(&db, &db.test.notes, [1, 2])?;
    drop(db);

    // The field renamed to `memos`, with no migration to rename the space
    assert_eq!(
        error::<Memos>(dir.path()),
        "`test/notes` is stored but not declared. Add a migration that removes or discards it, or declare it again."
    );
    let db = open::<Notes>(dir.path())?;
    assert_eq!(keys(&db.test.notes), [1, 2]);
    Ok(())
}

#[derive(SpaceGroup)]
struct Blobs {
    #[space(options = chunks())]
    blobs: LargeBlobSpace<[u8; 16]>,
}

#[derive(SpaceGroup)]
struct NumberedBlobs {
    #[space(options = chunks())]
    blobs: LargeBlobSpace<u32>,
}

#[derive(SpaceGroup)]
struct BlobsAsRows {
    blobs: StoreSpace<u32, Slice>,
}

#[test]
fn every_part_of_a_composite_space_is_stored_as_its_type() -> Result<()> {
    let dir = tempfile::tempdir()?;
    drop(open::<Blobs>(dir.path())?);
    assert_eq!(
        error::<NumberedBlobs>(dir.path()),
        "`test/blobs` is stored as `LargeBlobSpace<[u8; 16]>` but declared as `LargeBlobSpace<u32>`. Add a migration \
         that changes it."
    );

    // Declared as another kind, which opens other parts
    assert_eq!(
        error::<BlobsAsRows>(dir.path()),
        "`test/blobs` is stored as `LargeBlobSpace<[u8; 16]>` but declared as `StoreSpace<u32, Slice>`. Add a migration \
         that changes it."
    );
    Ok(())
}

#[derive(SpaceGroup)]
struct Held {
    #[space(options = HeldBlobOptions { blobs: vec![Variant::new("blobs"), Variant::new("originals")], chunks: chunks() })]
    files: HeldBlobSpace<[u8; 16], u32, u32>,
}

/// `Held` without its `originals`
#[derive(SpaceGroup)]
struct HeldBlobs {
    #[space(options = HeldBlobOptions { blobs: vec![Variant::new("blobs")], chunks: chunks() })]
    files: HeldBlobSpace<[u8; 16], u32, u32>,
}

#[test]
fn a_held_blob_variant_taken_out_fails_the_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    drop(open::<Held>(dir.path())?);
    assert_eq!(
        error::<HeldBlobs>(dir.path()),
        "`test/files.originals.chunks` is stored, but `test/files` as declared no longer opens it, like a held blob \
         variant that was taken out. Declare it again, or add a migration that discards `test/files`."
    );
    Ok(())
}

#[test]
fn a_held_blob_space_stages_each_variant_with_dedicated_chunks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    {
        let db = open::<Held>(dir.path())?;
        let files = &db.test.files;
        let originals = Variant::new("originals");
        assert!(files.size_of(&NoTx, [1; 16], Variant::new("thumbnails")).is_err());

        let staged = files.stage(originals, b"original", ChunkSize::MIN)?;
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        files.commit_held(&mut tx, [1; 16], &[&staged], 7, 1)?;
        tx.commit()??;
        assert_eq!(files.size_of(&NoTx, [1; 16], originals)?, Some(8));
    }
    // Each variant's manifests, chunks and staging, then the holds and the holder index
    assert_eq!(trees(dir.path())?, ["shared", "space#1", "space#4"]);
    Ok(())
}

#[derive(SpaceGroup)]
struct BadVariant {
    #[space(options = HeldBlobOptions { blobs: vec![Variant::new("a.b")], chunks: chunks() })]
    files: HeldBlobSpace<u32, u32, u32>,
}

#[test]
fn a_variant_name_holds_no_separator() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let invalid = error::<BadVariant>(dir.path());
    assert!(invalid.contains("`a.b` isn't a variant name"), "{invalid}");
    Ok(())
}

/// A held blob space's variants, and two search spaces, beside spaces named like their parts
#[derive(SpaceGroup)]
struct SideBySide {
    #[space(options = HeldBlobOptions { blobs: vec![Variant::new("blobs"), Variant::new("originals")], chunks: chunks() })]
    files: HeldBlobSpace<[u8; 16], u32, u32>,
    blobs: StoreSpace<u32, Slice>,
    postings: StoreSpace<u32, Slice>,
    search: SearchSpace<u32>,
    other: SearchSpace<u32>,
}

#[test]
fn every_part_is_named_after_its_space_so_any_names_can_sit_side_by_side() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open::<SideBySide>(dir.path())?;
    let spaces = &db.test;
    let mut tx = db.write_tx()?;
    spaces.search.index_document(&mut tx, 1, "apple")?;
    spaces.other.index_document(&mut tx, 1, "banana")?;
    tx.commit()??;
    let found = |space: &SearchSpace<u32>, query: &str| -> Result<Vec<u32>> {
        Ok(space.search(&NoTx, query)?.iter().map(|key| key.get()).collect())
    };
    assert_eq!((found(&spaces.search, "apple")?, found(&spaces.other, "apple")?), (vec![1], vec![]));
    Ok(())
}

#[derive(SpaceGroup)]
struct NotesAndMemos {
    notes: StoreSpace<u32, Slice>,
    memos: StoreSpace<u32, Slice>,
}

#[test]
fn a_keyspace_outside_the_layout_is_left_alone() -> Result<()> {
    let dir = tempfile::tempdir()?;
    drop(open::<Notes>(dir.path())?);
    let stray = || -> Result<_> {
        let db = fjall::OptimisticTxDatabase::builder(dir.path()).open()?;
        Ok((db.keyspace("test/memos", fjall::KeyspaceCreateOptions::default)?, db))
    };
    {
        let (stray, db) = stray()?;
        stray.inner().insert(1u32.to_be_bytes(), [])?;
        db.persist(PersistMode::SyncAll)?;
    }
    {
        let db = open::<NotesAndMemos>(dir.path())?;
        assert_eq!(keys(&db.test.memos), [] as [u32; 0]);
    }
    assert!(stray()?.0.inner().contains_key(1u32.to_be_bytes())?, "the stray keyspace keeps its row");
    Ok(())
}

struct IndexV1;

impl migrateable::Derivation for IndexV1 {
    const NAME: &'static str = "IndexV1";
    const FINGERPRINT: u128 = 1;
}

#[derive(SpaceGroup)]
struct Indexed {
    notes: StoreSpace<u32, Slice>,
    #[space(derived_by = IndexV1)]
    index: StoreSpace<u32, Slice>,
}

/// `Indexed` with the index stored as another type
#[derive(SpaceGroup)]
struct Reindexed {
    notes: StoreSpace<u32, Slice>,
    #[space(derived_by = IndexV1)]
    index: RkyvSpace<u32, u32>,
}

#[test]
fn a_group_declares_each_space_with_its_type() {
    type Rows = StoreSpace<u32, Slice>;
    let declared = |name, hash, derived, type_text| SpaceDecl {
        name,
        hash,
        derived,
        type_text,
    };
    let rows = Rows::HASH;
    let expected = [
        declared("notes", rows, false, "StoreSpace<u32, Slice>"),
        declared("index", rows, true, "StoreSpace<u32, Slice>"),
    ];
    assert_eq!(Indexed::SPACES, expected);
    assert_eq!(Store::SPACES[0].name, "by_name");
    assert_eq!(Store::SPACES[2].type_text, "LargeBlobSpace<[u8; 16]>");
}

#[test]
fn a_derived_space_is_rebuilt_by_its_derivation_whenever_it_starts_empty() -> Result<()> {
    let dir = tempfile::tempdir()?;
    {
        let db = open::<Indexed>(dir.path())?;
        assert_eq!(db.pending_rebuilds()?, ["IndexV1"], "a new derived space is built");
        insert(&db, &db.test.notes, [1])?;
        insert(&db, &db.test.index, [1])?;
        let mut tx = db.write_tx()?;
        db.clear_pending_rebuild(&mut tx, "IndexV1");
        tx.commit()??;
    }
    {
        let db = open::<Indexed>(dir.path())?;
        assert!(db.pending_rebuilds()?.is_empty(), "the rebuild started");
        assert_eq!(keys(&db.test.index), [1]);
    }

    // Stored as another type, it starts empty, while the plain space beside it keeps its rows
    let db = open::<Reindexed>(dir.path())?;
    assert_eq!(db.pending_rebuilds()?, ["IndexV1"]);
    assert!(db.test.index.is_empty(&NoTx)?);
    assert_eq!(keys(&db.test.notes), [1]);
    Ok(())
}

#[test]
fn a_handle_and_a_clone_reach_the_same_store() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = open::<Notes>(dir.path())?;
    let clone = db.clone();
    insert(&clone, &clone.test.notes, [1])?;
    let handle = db.handle();
    assert_eq!(db.test.notes.get(&handle.read_tx(), 1)?, Some(bytes(1)));
    Ok(())
}

#[test]
#[ignore = "stress"]
fn stress_undeclared_spaces_fail_the_open_and_keep_their_rows() {
    let problems = kerros::testkit::scenarios::undeclared_spaces_keep_their_rows(12, 4, 3_000, 512).unwrap();
    kerros::testkit::assert_none("spaces left undeclared", &problems);
}
