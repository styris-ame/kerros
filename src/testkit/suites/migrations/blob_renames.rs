//! Blob spaces renamed, held ones with their variants: every part's entry moves under its new name and keeps its id and
//! tree, so no blob is copied. A variant renamed onto an empty one replaces it, and onto one with blobs is refused. A
//! misspelled variant is left stored and refused by the open, and a crash before the rename lands reruns it.

#![allow(dead_code, reason = "a schema a test only opens a store with is never read")]

use std::collections::BTreeMap;

use anyhow::Result;
use kerros::testkit::store::{MetaRecords, Rows};
use kerros::testkit::world::chunks;
use kerros::testkit::{CrashPoint, TempStore, assert_none, opening};
use kerros::{
    BlobWriteTx, ChunkSize, Database, HeldBlobOptions, HeldBlobSpace, LargeBlobReader, LargeBlobSpace, Migration,
    MigrationSpaces, NoTx, Readable, Rename, Schema, SpaceGroup, Variant,
};

type Held = HeldBlobSpace<u32, u32, u8>;

const BLOBS: Variant = Variant::new("blobs");
const ORIGINALS: Variant = Variant::new("originals");
const DISPLAY: Variant = Variant::new("display");
const ORIGINAL: Variant = Variant::new("original");

fn held(blobs: Vec<Variant>) -> HeldBlobOptions {
    HeldBlobOptions {
        blobs,
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
pub struct FilesBefore {
    #[space(options = held(vec![BLOBS, ORIGINALS]))]
    pub files: Held,
    #[space(options = chunks())]
    pub previews: LargeBlobSpace<u32>,
}

#[derive(Schema)]
pub struct Before {
    pub files: FilesBefore,
}

/// Uploads two blobs, the first with both variants and two holds, the second with only `blobs`, and a preview
fn fill(database: &Database<Before>) -> Result<()> {
    let files = &database.files.files;
    let first = [files.stage(BLOBS, b"first shown", ChunkSize::MIN)?, files.stage(ORIGINALS, b"first", ChunkSize::MIN)?];
    let second = files.stage(BLOBS, b"second shown", ChunkSize::MIN)?;
    let preview = database.files.previews.stage(b"preview", ChunkSize::MIN)?;
    let mut tx = BlobWriteTx::new(database.write_tx()?);
    assert!(files.commit_held(&mut tx, 1, &[&first[0], &first[1]], 10, 0)?);
    assert!(files.hold(&mut tx, 1, 11, 1)?);
    assert!(files.commit_held(&mut tx, 2, &[&second], 10, 0)?);
    assert!(database.files.previews.commit(&mut tx, 7, &preview)?);
    tx.commit()??;
    Ok(())
}

/// Every byte of `variant` of the blob `key`, if it has one
fn read(files: &Held, tx: &impl Readable, key: u32, variant: Variant) -> Result<Option<Vec<u8>>> {
    files.reader(tx, key, variant)?.map(bytes).transpose()
}

fn bytes(reader: LargeBlobReader) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for chunk in reader {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(bytes)
}

/// The holds on the blob `key`, by holder
fn holds(files: &Held, key: u32) -> Result<Vec<(u32, Vec<u8>)>> {
    Ok(files.holds(&NoTx, key)?.into_iter().map(|(holder, reasons)| (holder.get(), reasons)).collect())
}

/// Every keyspace's rows but `meta`'s, which is all a rename may write
fn data(store: &TempStore) -> Result<BTreeMap<String, Rows>> {
    let mut dump = store.dump()?;
    dump.remove("meta");
    Ok(dump)
}

/// Checks each part `before` has under the space `from` is recorded under the name `renamed` gives it `after`, with the
/// same id and tree, and nothing is left under its old name
fn assert_moved_in_place(before: &MetaRecords, after: &MetaRecords, from: &str, renamed: impl Fn(&str) -> String) {
    let parts: Vec<(&String, _)> = before.spaces.iter().filter(|(name, _)| name.starts_with(&format!("{from}."))).collect();
    assert!(!parts.is_empty(), "`{from}` has parts");
    for (name, entry) in parts {
        let onto = renamed(name);
        let moved = after.spaces.get(&onto).unwrap_or_else(|| panic!("`{name}` isn't recorded as `{onto}`"));
        assert_eq!((moved.id, &moved.tree), (entry.id, &entry.tree), "`{name}` kept its id and tree as `{onto}`");
        if onto != *name {
            assert!(!after.spaces.contains_key(name.as_str()), "nothing is left under `{name}`");
        }
    }
}

#[derive(Migration)]
#[migration(group = files)]
pub struct MoveMedia {
    #[migration(to = "media/uploads", variants("blobs" = "display", "originals" = "original"))]
    files: Rename<Held>,
    #[migration(to = "media/previews")]
    previews: Rename<LargeBlobSpace<u32>>,
}

#[derive(SpaceGroup)]
pub struct MediaSpaces {
    #[space(options = held(vec![DISPLAY, ORIGINAL]))]
    pub uploads: Held,
    #[space(options = chunks())]
    pub previews: LargeBlobSpace<u32>,
}

#[derive(Schema)]
#[schema(migrations = [MoveMedia])]
pub struct Moved {
    pub media: MediaSpaces,
}

/// Checks the moved store has every blob, hold and preview `fill` wrote, under their new names
fn assert_moved(database: &Database<Moved>) -> Result<()> {
    let uploads = &database.media.uploads;
    assert_eq!(read(uploads, &NoTx, 1, DISPLAY)?.as_deref(), Some(&b"first shown"[..]));
    assert_eq!(read(uploads, &NoTx, 1, ORIGINAL)?.as_deref(), Some(&b"first"[..]));
    assert_eq!(read(uploads, &NoTx, 2, DISPLAY)?.as_deref(), Some(&b"second shown"[..]));
    assert_eq!(read(uploads, &NoTx, 2, ORIGINAL)?, None);
    assert_eq!(holds(uploads, 1)?, [(10, vec![0]), (11, vec![1])]);
    assert_eq!(holds(uploads, 2)?, [(10, vec![0])]);
    let preview = database.media.previews.reader(&NoTx, 7)?.map(bytes).transpose()?;
    assert_eq!(preview.as_deref(), Some(&b"preview"[..]));
    Ok(())
}

#[test]
fn a_held_blob_space_and_a_blob_space_move_to_another_group_with_the_variants_renamed_and_no_blob_copied() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    let before = store.raw()?.meta()?;

    store.with::<Moved, _>(|database| {
        assert_moved(database)?;
        // A held blob space renamed keeps working: a new blob, a release that lets one go
        let uploads = &database.media.uploads;
        let third = uploads.stage(DISPLAY, b"third", ChunkSize::MIN)?;
        let mut tx = BlobWriteTx::new(database.write_tx()?);
        assert!(uploads.commit_held(&mut tx, 3, &[&third], 12, 0)?);
        uploads.release(&mut tx, 2, 10, &0)?;
        tx.commit()??;
        assert_eq!(read(uploads, &NoTx, 3, DISPLAY)?.as_deref(), Some(&b"third"[..]));
        assert_eq!(read(uploads, &NoTx, 2, DISPLAY)?, None, "its last hold gone, the blob went");
        Ok(())
    })?;

    let after = store.raw()?.meta()?;
    let variant = |part: &str| part.replace(".blobs.", ".display.").replace(".originals.", ".original.");
    assert_moved_in_place(&before, &after, "files/files", |name| variant(&name.replace("files/files", "media/uploads")));
    assert_moved_in_place(&before, &after, "files/previews", |name| name.replace("files/previews", "media/previews"));
    assert!(after.spaces.keys().all(|name| !name.starts_with("files/")), "nothing is left in `files`: {after:?}");
    assert_eq!(after.next_space_id, before.next_space_id, "no part got a new id");
    assert_none("the audit after the rename", &store.audit()?);
    Ok(())
}

#[test]
fn a_rename_writes_nothing_but_meta() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    let rows = data(&store)?;
    store.with::<Moved, _>(assert_moved)?;
    assert_eq!(data(&store)?, rows, "every row of every keyspace but `meta` is where it was");
    Ok(())
}

#[derive(Migration)]
#[migration(group = files)]
pub struct RenameVariants {
    #[migration(variants("blobs" = "display", "originals" = "original", "thumbnails" = "thumbnail"))]
    files: Rename<Held>,
}

#[derive(SpaceGroup)]
pub struct FilesRenamed {
    #[space(options = held(vec![DISPLAY, ORIGINAL, Variant::new("thumbnail")]))]
    pub files: Held,
    #[space(options = chunks())]
    pub previews: LargeBlobSpace<u32>,
}

#[derive(Schema)]
#[schema(migrations = [RenameVariants])]
pub struct Renamed {
    pub files: FilesRenamed,
}

#[derive(Migration)]
#[migration(group = files)]
pub struct RenameVariantsReordered {
    #[migration(variants("thumbnails" = "thumbnail", "originals" = "original", "blobs" = "display"))]
    files: Rename<Held>,
}

#[derive(Migration)]
#[migration(group = files)]
pub struct RenameOneVariant {
    #[migration(variants("blobs" = "display"))]
    files: Rename<Held>,
}

#[test]
fn a_variant_rename_keeps_the_space_s_name_and_is_hashed_whatever_order_it_lists_them_in() {
    let op = RenameVariants::DECLARATION.ops[0];
    assert_eq!((op.kind, op.space, op.to), (kerros::OpKind::Rename, "files/files", None));
    assert_eq!(op.variants, [("blobs", "display"), ("originals", "original"), ("thumbnails", "thumbnail")]);
    assert_eq!(RenameVariantsReordered::DECLARATION.ops[0].variants, op.variants, "listed by old name");
    assert_eq!(RenameVariantsReordered::DECLARATION.hash, RenameVariants::DECLARATION.hash);
    assert_ne!(RenameOneVariant::DECLARATION.hash, RenameVariants::DECLARATION.hash, "the renames are hashed");
}

#[test]
fn variants_alone_are_renamed_under_the_space_s_own_name_skipping_one_the_store_doesn_t_have() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    let before = store.raw()?.meta()?;
    let rows = data(&store)?;
    store.with::<Renamed, _>(|database| {
        let files = &database.files.files;
        assert_eq!(read(files, &NoTx, 1, DISPLAY)?.as_deref(), Some(&b"first shown"[..]));
        assert_eq!(read(files, &NoTx, 1, ORIGINAL)?.as_deref(), Some(&b"first"[..]));
        assert_eq!(read(files, &NoTx, 1, Variant::new("thumbnail"))?, None, "the store had no thumbnails to rename");
        assert_eq!(holds(files, 1)?, [(10, vec![0]), (11, vec![1])]);
        let preview = database.files.previews.reader(&NoTx, 7)?.map(bytes).transpose()?;
        assert_eq!(preview.as_deref(), Some(&b"preview"[..]), "the space beside it is untouched");
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    let variant = |part: &str| part.replace(".blobs.", ".display.").replace(".originals.", ".original.");
    assert_moved_in_place(&before, &after, "files/files", variant);
    assert_moved_in_place(&before, &after, "files/previews", str::to_owned);
    let rows_after = data(&store)?;
    assert!(rows.iter().all(|(keyspace, rows)| rows_after.get(keyspace) == Some(rows)), "no row moved or changed");
    assert_none("the audit after the rename", &store.audit()?);
    Ok(())
}

/// `blobs` misspelled, so it isn't renamed
#[derive(Migration)]
#[migration(group = files)]
pub struct MisspeltVariant {
    #[migration(variants("blob" = "display", "originals" = "original", "thumbnails" = "thumbnail"))]
    files: Rename<Held>,
}

#[derive(Schema)]
#[schema(migrations = [MisspeltVariant])]
pub struct Misspelt {
    pub files: FilesRenamed,
}

#[test]
fn a_misspelled_variant_leaves_its_blobs_stored_and_the_open_refuses_the_store() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    let rows = data(&store)?;
    let Err(error) = store.open::<Misspelt>() else {
        panic!("the store opened with its `blobs` variant left behind");
    };
    let error = format!("{error:#}");
    assert!(error.contains("`files/files.blobs."), "{error}");
    assert!(error.contains("is stored, but `files/files` as declared no longer opens it"), "{error}");
    assert_eq!(data(&store)?, rows, "every blob is where it was");
    let backup = store.raw()?.meta()?.pre_migration_backup;
    assert!(backup.is_some(), "the backup taken before the migration ran is there to restore");
    Ok(())
}

#[derive(Migration)]
#[migration(group = files)]
pub struct SwapVariants {
    #[migration(variants("blobs" = "originals", "originals" = "blobs"))]
    files: Rename<Held>,
}

#[derive(Schema)]
#[schema(migrations = [SwapVariants])]
pub struct Swapped {
    pub files: FilesBefore,
}

#[test]
fn two_variants_swap_names() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    store.with::<Swapped, _>(|database| {
        let files = &database.files.files;
        assert_eq!(read(files, &NoTx, 1, ORIGINALS)?.as_deref(), Some(&b"first shown"[..]));
        assert_eq!(read(files, &NoTx, 1, BLOBS)?.as_deref(), Some(&b"first"[..]));
        assert_eq!(read(files, &NoTx, 2, ORIGINALS)?.as_deref(), Some(&b"second shown"[..]));
        assert_eq!(read(files, &NoTx, 2, BLOBS)?, None);
        Ok(())
    })?;
    assert_none("the audit after the swap", &store.audit()?);
    Ok(())
}

#[derive(Migration)]
#[migration(group = files)]
pub struct OriginalsShown {
    #[migration(variants("originals" = "blobs"))]
    files: Rename<Held>,
}

#[derive(SpaceGroup)]
pub struct FilesShown {
    #[space(options = held(vec![BLOBS]))]
    pub files: Held,
    #[space(options = chunks())]
    pub previews: LargeBlobSpace<u32>,
}

#[derive(Schema)]
#[schema(migrations = [OriginalsShown])]
pub struct Shown {
    pub files: FilesShown,
}

#[test]
fn a_variant_renamed_onto_one_with_blobs_is_refused_and_onto_an_empty_one_replaces_it() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    let rows = data(&store)?;
    let Err(error) = store.open::<Shown>() else {
        panic!("the rename onto a variant with blobs ran");
    };
    assert!(
        format!("{error:#}").ends_with(
            "migration `OriginalsShown` renames the variant `originals` of `files/files` to `blobs`, but the store already \
             has a `blobs` variant of it with blobs. Merging the two isn't something to guess at, so rename `originals` to \
             a name the space doesn't have."
        ),
        "{error:#}"
    );
    assert_eq!(data(&store)?, rows, "the refused migration wrote nothing");
    assert!(store.raw()?.meta()?.last_migration.is_none(), "or recorded itself");
    store.with::<Before, _>(|database| {
        assert_eq!(read(&database.files.files, &NoTx, 1, BLOBS)?.as_deref(), Some(&b"first shown"[..]), "left as it was");
        Ok(())
    })?;

    // Only originals: the empty `blobs` variant's parts are in the way, and go
    let store = TempStore::new()?;
    store.with::<Before, _>(|database| {
        let files = &database.files.files;
        let original = files.stage(ORIGINALS, b"only the original", ChunkSize::MIN)?;
        let mut tx = BlobWriteTx::new(database.write_tx()?);
        assert!(files.commit_held(&mut tx, 1, &[&original], 10, 0)?);
        tx.commit()??;
        Ok(())
    })?;
    let before = store.raw()?.meta()?;
    store.with::<Shown, _>(|database| {
        let files = &database.files.files;
        assert_eq!(read(files, &NoTx, 1, BLOBS)?.as_deref(), Some(&b"only the original"[..]));
        assert_eq!(holds(files, 1)?, [(10, vec![0])]);
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    assert_moved_in_place(&before, &after, "files/files.originals", |name| name.replace(".originals.", ".blobs."));
    let raw = store.raw()?;
    let empty_chunks = &before.spaces["files/files.blobs.chunks"];
    assert!(!raw.exists(&empty_chunks.tree), "the empty variant's chunk tree `{}` is dropped", empty_chunks.tree);
    assert!(!after.trees.contains_key(&empty_chunks.tree), "and its settings forgotten");
    assert!(after.spaces.values().all(|entry| entry.id != empty_chunks.id), "nothing has its id");
    drop(raw);
    assert_none("the audit after the rename", &store.audit()?);
    Ok(())
}

/// The held blob space whose variants `RenameVariants` renamed, dropped by a later migration
#[derive(Migration)]
#[migration(group = files)]
pub struct DropRenamedFiles {
    files: kerros::Discard<Held>,
}

#[derive(SpaceGroup)]
pub struct PreviewsOnly {
    #[space(options = chunks())]
    pub previews: LargeBlobSpace<u32>,
}

/// Compiles only if the history replays a rename of variants alone as keeping the space under its name
#[derive(Schema)]
#[schema(migrations = [RenameVariants, DropRenamedFiles])]
pub struct Dropped {
    pub files: PreviewsOnly,
}

#[test]
fn a_space_whose_variants_were_renamed_can_be_dropped_after() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Before, _>(fill)?;
    store.with::<Dropped, _>(|database| {
        let preview = database.files.previews.reader(&NoTx, 7)?.map(bytes).transpose()?;
        assert_eq!(preview.as_deref(), Some(&b"preview"[..]));
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    assert!(after.spaces.keys().all(|name| !name.starts_with("files/files.")), "every part went: {after:?}");
    assert_none("the audit after both", &store.audit()?);
    Ok(())
}

#[test]
fn a_crash_before_the_rename_lands_reruns_it_on_the_next_open() -> Result<()> {
    for point in [CrashPoint::Described, CrashPoint::MigrationCommitted, CrashPoint::MigrationSynced] {
        let store = TempStore::new()?;
        store.with::<Before, _>(fill)?;
        let rows = data(&store)?;
        store.crash(opening::<Moved>, point, 1)?;
        store.with::<Moved, _>(assert_moved)?;
        assert_eq!(data(&store)?, rows, "after a crash at {}, no row moved", point.name());
        assert_none("the audit after the rerun", &store.audit()?);
    }
    Ok(())
}
