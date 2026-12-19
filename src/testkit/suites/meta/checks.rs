//! 1.4's checks on plain spaces: one stored as another type or not declared fails the open, which writes nothing

#![allow(dead_code, reason = "most groups are only opened, to see what the open does with them")]

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::world::{
    NoteKeyV1, NoteKeyV2, NoteV1, NoteV2, OrgKeyV1, OrgKeyV2, Solo, TagKeyV1, TagKeyV2, chunks, dedicated, notes,
};
use kerros::testkit::{TempStore, assert_none};
use kerros::{
    AliasSpace, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx, PersistMode, RkyvSpace, Schema, SearchSpace, Slice,
    SpaceGroup, StoreSpace, Variant,
};
use migrateable::HashedTypeDef;

fn changed(space: &str, stored: &str, declared: &str) -> String {
    format!("`test/{space}` is stored as `{stored}` but declared as `{declared}`. Add a migration that changes it.")
}

fn undeclared(space: &str) -> String {
    format!("`{space}` is stored but not declared. Add a migration that removes or discards it, or declare it again.")
}

/// Creates a store as `Stored`, then checks that opening it as `Declared` fails with `expected`, writing nothing, and
/// that it still opens as it was stored
fn refused<Stored, Declared>(expected: &str) -> Result<()>
where
    Stored: Schema,
    Declared: Schema,
{
    let store = TempStore::new()?;
    drop(store.open::<Stored>()?);
    assert_eq!(store.refusal::<Declared>()?, expected);
    drop(store.open::<Stored>()?);
    assert_none("the audit once it's opened as it was stored", &store.audit()?);
    Ok(())
}

fn held() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![Variant::new("blobs"), Variant::new("originals")],
        chunks: chunks(),
    }
}

/// Groups of one space each, `space`, as each kind can be declared
macro_rules! one {
    ($($(#[$attr:meta])* $group:ident: $ty:ty;)*) => {$(
        #[derive(SpaceGroup)]
        struct $group {
            $(#[$attr])*
            space: $ty,
        }
    )*};
}

one! {
    Notes: RkyvSpace<NoteKeyV1, NoteV1>;
    NotesV2: RkyvSpace<NoteKeyV1, NoteV2>;
    NotesRekeyed: RkyvSpace<NoteKeyV2, NoteV1>;
    #[space(options = dedicated())]
    DedicatedNotes: RkyvSpace<NoteKeyV1, NoteV1>;
    #[space(options = dedicated())]
    DedicatedNotesV2: RkyvSpace<NoteKeyV1, NoteV2>;
    NotesAsRows: StoreSpace<NoteKeyV1, Slice>;
    Tags: StoreSpace<TagKeyV1, Slice>;
    TagsRekeyed: StoreSpace<TagKeyV2, Slice>;
    TagsAsAliases: AliasSpace<TagKeyV1, OrgKeyV1>;
    Aliases: AliasSpace<String, OrgKeyV1>;
    AliasesRetargeted: AliasSpace<String, OrgKeyV2>;
    AliasesRekeyed: AliasSpace<u64, OrgKeyV1>;
    #[space(options = chunks())]
    Blobs: LargeBlobSpace<u32>;
    #[space(options = chunks())]
    BlobsRekeyed: LargeBlobSpace<u64>;
    Search: SearchSpace<u32>;
    SearchRekeyed: SearchSpace<[u8; 16]>;
    #[space(options = held())]
    Held: HeldBlobSpace<[u8; 16], u32, u32>;
    #[space(options = held())]
    HeldRekeyed: HeldBlobSpace<[u8; 32], u32, u32>;
    #[space(options = held())]
    HeldByOthers: HeldBlobSpace<[u8; 16], u64, u32>;
    #[space(options = held())]
    HeldForOtherReasons: HeldBlobSpace<[u8; 16], u32, u64>;
}

#[test]
fn a_space_declared_as_another_type_fails_naming_both_and_writes_nothing() -> Result<()> {
    let rkyv = "RkyvSpace<NoteKeyV1, NoteV1>";
    refused::<Solo<Notes>, Solo<NotesV2>>(&changed("space", rkyv, "RkyvSpace<NoteKeyV1, NoteV2>"))?;
    refused::<Solo<Notes>, Solo<NotesRekeyed>>(&changed("space", rkyv, "RkyvSpace<NoteKeyV2, NoteV1>"))?;
    refused::<Solo<DedicatedNotes>, Solo<DedicatedNotesV2>>(&changed("space", rkyv, "RkyvSpace<NoteKeyV1, NoteV2>"))?;
    // A placement changed along with the type is refused before anything moves
    refused::<Solo<Notes>, Solo<DedicatedNotesV2>>(&changed("space", rkyv, "RkyvSpace<NoteKeyV1, NoteV2>"))?;
    refused::<Solo<Notes>, Solo<NotesAsRows>>(&changed("space", rkyv, "StoreSpace<NoteKeyV1, Slice>"))?;

    let tags = "StoreSpace<TagKeyV1, Slice>";
    refused::<Solo<Tags>, Solo<TagsRekeyed>>(&changed("space", tags, "StoreSpace<TagKeyV2, Slice>"))?;
    refused::<Solo<Tags>, Solo<TagsAsAliases>>(&changed("space", tags, "AliasSpace<TagKeyV1, OrgKeyV1>"))?;

    let aliases = "AliasSpace<String, OrgKeyV1>";
    refused::<Solo<Aliases>, Solo<AliasesRetargeted>>(&changed("space", aliases, "AliasSpace<String, OrgKeyV2>"))?;
    refused::<Solo<Aliases>, Solo<AliasesRekeyed>>(&changed("space", aliases, "AliasSpace<u64, OrgKeyV1>"))?;

    // A composite space is named once, as the space, whichever of its parts disagree
    refused::<Solo<Blobs>, Solo<BlobsRekeyed>>(&changed("space", "LargeBlobSpace<u32>", "LargeBlobSpace<u64>"))?;
    refused::<Solo<Search>, Solo<SearchRekeyed>>(&changed("space", "SearchSpace<u32>", "SearchSpace<[u8; 16]>"))?;
    let held = "HeldBlobSpace<[u8; 16], u32, u32>";
    refused::<Solo<Held>, Solo<HeldRekeyed>>(&changed("space", held, "HeldBlobSpace<[u8; 32], u32, u32>"))?;
    refused::<Solo<Held>, Solo<HeldByOthers>>(&changed("space", held, "HeldBlobSpace<[u8; 16], u64, u32>"))?;
    refused::<Solo<Held>, Solo<HeldForOtherReasons>>(&changed("space", held, "HeldBlobSpace<[u8; 16], u32, u64>"))?;

    // Composites declared as each other, or as rows
    refused::<Solo<Blobs>, Solo<Search>>(&changed("space", "LargeBlobSpace<u32>", "SearchSpace<u32>"))?;
    refused::<Solo<Search>, Solo<Blobs>>(&changed("space", "SearchSpace<u32>", "LargeBlobSpace<u32>"))?;
    refused::<Solo<Held>, Solo<Notes>>(&changed("space", held, rkyv))?;
    refused::<Solo<Notes>, Solo<Held>>(&changed("space", rkyv, held))
}

/// The same name for another layout, as a type changed in place under its name would be
mod before {
    use super::*;

    #[derive(
        rkyv::Archive,
        rkyv::Serialize,
        rkyv::Deserialize,
        HashedTypeDef,
        zerompk::ToMessagePack,
        zerompk::FromMessagePack,
        specta::Type,
    )]
    pub struct Note {
        pub text: String,
    }
}

mod after {
    use super::*;

    #[derive(
        rkyv::Archive,
        rkyv::Serialize,
        rkyv::Deserialize,
        HashedTypeDef,
        zerompk::ToMessagePack,
        zerompk::FromMessagePack,
        specta::Type,
    )]
    pub struct Note {
        pub text: String,
        pub pinned: bool,
    }
}

one! {
    Before: RkyvSpace<NoteKeyV1, before::Note>;
    After: RkyvSpace<NoteKeyV1, after::Note>;
}

#[test]
fn a_type_changed_in_place_is_named_as_changed_since() -> Result<()> {
    refused::<Solo<Before>, Solo<After>>(
        "`test/space` is stored as `RkyvSpace<NoteKeyV1, Note>`, which has changed since. Add a migration that changes it.",
    )
}

#[derive(SpaceGroup)]
struct Every {
    notes: RkyvSpace<NoteKeyV1, NoteV1>,
    #[space(options = dedicated())]
    tags: StoreSpace<TagKeyV1, Slice>,
    aliases: AliasSpace<String, OrgKeyV1>,
    #[space(options = chunks())]
    blobs: LargeBlobSpace<u32>,
    search: SearchSpace<u32>,
    #[space(options = held())]
    files: HeldBlobSpace<[u8; 16], u32, u32>,
}

/// `Every` with only its notes and its search left
#[derive(SpaceGroup)]
struct NotesAndSearch {
    notes: RkyvSpace<NoteKeyV1, NoteV1>,
    search: SearchSpace<u32>,
}

/// `Every` with its notes changed and its search taken out, and a new space beside them
#[derive(SpaceGroup)]
struct ChangedAndNew {
    notes: RkyvSpace<NoteKeyV1, NoteV2>,
    #[space(options = dedicated())]
    tags: StoreSpace<TagKeyV1, Slice>,
    aliases: AliasSpace<String, OrgKeyV1>,
    #[space(options = chunks())]
    blobs: LargeBlobSpace<u32>,
    #[space(options = held())]
    files: HeldBlobSpace<[u8; 16], u32, u32>,
    added: RkyvSpace<NoteKeyV1, NoteV1>,
}

#[derive(Schema)]
#[schema(migrations = [])]
struct Two<First, Second> {
    first: First,
    second: Second,
}

#[derive(Schema)]
#[schema(migrations = [])]
struct FirstOnly<First> {
    first: First,
}

/// Opens `store` as `Solo<Every>` and writes a row to each of its spaces of rows
fn fill_every(store: &TempStore) -> Result<()> {
    store.with::<Solo<Every>, _>(|db| {
        let every = &db.test;
        let mut tx = db.write_tx()?;
        for (key, note) in notes(1, 5) {
            every.notes.insert(&mut tx, key, note)?;
        }
        every.tags.insert(
            &mut tx,
            TagKeyV1 {
                name: "tag".into(),
            },
            Slice::from(&b"1"[..]),
        )?;
        every.aliases.insert(
            &mut tx,
            "org",
            OrgKeyV1 {
                id: 3,
            },
        )?;
        every.search.index_document(&mut tx, 4, "a searchable note")?;
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        Ok(())
    })
}

#[test]
fn every_space_stored_and_not_declared_fails_the_open_naming_it_and_writes_nothing() -> Result<()> {
    let store = TempStore::new()?;
    fill_every(&store)?;
    let expected = ["test/aliases", "test/blobs", "test/files", "test/tags"].map(undeclared).join("\n");
    assert_eq!(store.refusal::<Solo<NotesAndSearch>>()?, expected);

    // Every refusal at once, each space named once, in order
    let expected = [undeclared("test/search"), changed("notes", "RkyvSpace<NoteKeyV1, NoteV1>", "RkyvSpace<NoteKeyV1, NoteV2>")];
    let refused = store.refusal::<Solo<ChangedAndNew>>()?;
    assert_eq!(refused.lines().collect::<Vec<_>>(), [&expected[1], &expected[0]], "{refused}");

    // Nothing was lost or recorded, the new space included
    store.with::<Solo<Every>, _>(|db| {
        assert_eq!(db.test.notes.len(&NoTx)?, 5);
        assert_eq!(db.test.search.search(&NoTx, "searchable")?.len(), 1);
        Ok(())
    })?;
    assert!(!store.raw()?.meta()?.spaces.contains_key("test/added"));
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_group_taken_out_of_the_schema_names_every_space_it_held() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Two<Notes, Every>>()?);
    let expected = ["aliases", "blobs", "files", "notes", "search", "tags"].map(|space| undeclared(&format!("second/{space}")));
    assert_eq!(store.refusal::<FirstOnly<Notes>>()?, expected.join("\n"));

    // A group declared as another, with none of the spaces it held, is the same
    assert_eq!(store.refusal::<Two<Notes, Notes>>()?, expected.join("\n"));
    Ok(())
}

#[test]
fn a_declared_space_with_no_entry_starts_empty_under_the_next_id() -> Result<()> {
    let store = TempStore::new()?;
    fill_every(&store)?;
    let before = store.raw()?.meta()?;
    let next = before.next_space_id.expect("a store with spaces records its next id");

    #[derive(SpaceGroup)]
    struct Grown {
        notes: RkyvSpace<NoteKeyV1, NoteV1>,
        #[space(options = dedicated())]
        tags: StoreSpace<TagKeyV1, Slice>,
        aliases: AliasSpace<String, OrgKeyV1>,
        #[space(options = chunks())]
        blobs: LargeBlobSpace<u32>,
        search: SearchSpace<u32>,
        #[space(options = held())]
        files: HeldBlobSpace<[u8; 16], u32, u32>,
        added: RkyvSpace<NoteKeyV1, NoteV1>,
        #[space(options = dedicated())]
        added_dedicated: RkyvSpace<NoteKeyV1, NoteV1>,
    }

    store.with::<Solo<Grown>, _>(|db| {
        assert!(db.test.added.is_empty(&NoTx)? && db.test.added_dedicated.is_empty(&NoTx)?);
        assert_eq!(db.test.notes.len(&NoTx)?, 5);
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    let id = |space: &str| after.spaces[space].id;
    assert_eq!((id("test/added"), id("test/added_dedicated")), (next as u16, next as u16 + 1));
    assert_eq!(after.spaces["test/added_dedicated"].tree, format!("space#{}", next + 1));
    for (name, entry) in &before.spaces {
        assert_eq!(after.spaces.get(name), Some(entry), "`{name}` is as it was");
    }
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn a_counter_behind_the_ids_in_use_never_hands_one_out_again() -> Result<()> {
    let store = TempStore::new()?;
    fill_every(&store)?;
    let before = store.raw()?.meta()?;
    let highest = before.spaces.values().map(|entry| entry.id).max().expect("the store has spaces");
    // The counter lost, as a corrupt or hand-edited meta might have it
    store.raw()?.plant_next_space_id(0)?;

    #[derive(SpaceGroup)]
    struct Grown {
        notes: RkyvSpace<NoteKeyV1, NoteV1>,
        #[space(options = dedicated())]
        tags: StoreSpace<TagKeyV1, Slice>,
        aliases: AliasSpace<String, OrgKeyV1>,
        #[space(options = chunks())]
        blobs: LargeBlobSpace<u32>,
        search: SearchSpace<u32>,
        #[space(options = held())]
        files: HeldBlobSpace<[u8; 16], u32, u32>,
        added: RkyvSpace<NoteKeyV1, NoteV1>,
    }

    store.with::<Solo<Grown>, _>(|db| {
        assert!(db.test.added.is_empty(&NoTx)?, "the new space doesn't read another's rows");
        assert_eq!(db.test.notes.len(&NoTx)?, 5);
        Ok(())
    })?;
    let after = store.raw()?.meta()?;
    assert_eq!(after.spaces["test/added"].id, highest + 1, "the new id is past every one in use");
    assert_eq!(after.next_space_id, Some(u32::from(highest) + 2));
    assert_none("the audit", &store.audit()?);
    Ok(())
}
