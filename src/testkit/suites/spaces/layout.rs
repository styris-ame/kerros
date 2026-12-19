//! Every kind's rows as stored: `[id₀, id₁, key…]` in `shared`, `[key…]` in a tree of its own, parts included
//!
//! Nothing else is in any tree, and no version byte anywhere.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use easy_rkyv::Rkyv;
use kerros::prelude::*;
use kerros::testkit::store::{MetaRecords, Rows};
use kerros::testkit::world::{ContactKeyV1, NoteKeyV1, NoteV1, OrgKeyV1, Solo, TagKeyV1, chunks, dedicated};
use kerros::testkit::{TempStore, assert_none};
use kerros::{
    AliasSpace, BlobWriteTx, ChunkSize, DEFAULT_MIN_TOKEN_LENGTH, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx,
    PersistMode, RkyvSpace, SearchSpace, Slice, SpaceGroup, SpaceType, StoreSpace, Variant, encode_key, tokenize,
};

type Notes = RkyvSpace<NoteKeyV1, NoteV1>;
type Tags = StoreSpace<TagKeyV1, Slice>;
type Names = AliasSpace<String, OrgKeyV1>;
type Blobs = LargeBlobSpace<ContactKeyV1>;
type Search = SearchSpace<NoteKeyV1>;
type Files = HeldBlobSpace<[u8; 16], ContactKeyV1, u32>;

fn held() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![Variant::new("blobs"), Variant::new("originals")],
        chunks: chunks(),
    }
}

/// Every kind, the spaces of rows both shared and dedicated
#[derive(SpaceGroup)]
struct Every {
    notes: Notes,
    #[space(options = dedicated())]
    dedicated_notes: Notes,
    tags: Tags,
    #[space(options = dedicated())]
    dedicated_tags: Tags,
    names: Names,
    #[space(options = dedicated())]
    dedicated_names: Names,
    #[space(options = chunks())]
    blobs: Blobs,
    search: Search,
    #[space(options = held())]
    files: Files,
}

fn note_key(contact: u32, at: u64) -> NoteKeyV1 {
    NoteKeyV1 {
        contact,
        at,
    }
}

fn note(text: &str) -> NoteV1 {
    NoteV1 {
        text: text.to_owned(),
    }
}

fn tag(name: &str) -> TagKeyV1 {
    TagKeyV1 {
        name: name.to_owned(),
    }
}

fn contact(id: u32) -> ContactKeyV1 {
    ContactKeyV1 {
        id,
    }
}

const NOTES: [(u32, u64, &str); 4] = [(0, 0, ""), (0, u64::MAX, "last"), (u32::MAX, 0, "edge"), (7, 7, "seven")];
const TAGS: [&str; 4] = ["", "a", "a\0", "\u{10FFFF}"];
const NAMES: [(&str, u16); 4] = [("", 0), ("acme", 1), ("acme\0", 2), ("zz", u16::MAX)];
/// Blob sizes: none, under a chunk, and over two of the smallest chunks
const BLOBS: [(u32, usize); 3] = [(0, 0), (1, 10), (u32::MAX, 150_000)];
const DOCUMENTS: [(u32, u64, &str); 2] = [(1, 2, "apples and oranges"), (u32::MAX, u64::MAX, "oranges, pears and plums")];
const FILE: [u8; 16] = [7; 16];

fn blob(len: usize) -> Vec<u8> {
    (0..len).map(|index| (index % 251) as u8).collect()
}

/// Writes every row the layout is checked against
fn fill(store: &TempStore) -> Result<()> {
    store.with::<Solo<Every>, _>(|db| {
        let every = &db.test;
        let staged: Vec<_> =
            BLOBS.iter().map(|(_, len)| every.blobs.stage(&blob(*len), ChunkSize::MIN)).collect::<Result<_>>()?;
        let (blobs, originals) = (Variant::new("blobs"), Variant::new("originals"));
        let file_blob = every.files.stage(blobs, &blob(5), ChunkSize::MIN)?;
        let file_original = every.files.stage(originals, &blob(70_000), ChunkSize::MIN)?;

        let mut tx = BlobWriteTx::new(db.write_tx()?);
        for (contact, at, text) in NOTES {
            every.notes.insert(&mut tx, note_key(contact, at), note(text))?;
            every.dedicated_notes.insert(&mut tx, note_key(contact, at), note(text))?;
        }
        for name in TAGS {
            every.tags.insert(&mut tx, tag(name), Slice::from(name.as_bytes()))?;
            every.dedicated_tags.insert(&mut tx, tag(name), Slice::from(name.as_bytes()))?;
        }
        // An empty key is stored as nothing in a tree of its own, which `isolation` covers
        for (name, org) in NAMES {
            every.names.insert(
                &mut tx,
                name,
                OrgKeyV1 {
                    id: org,
                },
            )?;
            if !name.is_empty() {
                every.dedicated_names.insert(
                    &mut tx,
                    name,
                    OrgKeyV1 {
                        id: org,
                    },
                )?;
            }
        }
        for ((id, _), staged) in BLOBS.iter().zip(&staged) {
            assert!(every.blobs.commit(&mut tx, contact(*id), staged)?, "the blob is new");
        }
        let (first, second) = (DOCUMENTS[0], DOCUMENTS[1]);
        every.search.index_document(&mut tx, note_key(first.0, first.1), first.2)?;
        every.search.index_parts(&mut tx, note_key(second.0, second.1), second.2, [(1u8, "kiwis")])?;
        assert!(every.files.commit_held(&mut tx, FILE, &[&file_blob, &file_original], contact(3), 9)?);
        assert!(every.files.hold(&mut tx, FILE, contact(4), 1)?);
        assert!(every.files.hold(&mut tx, FILE, contact(4), 2)?);
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        assert_eq!(every.names.get(&NoTx, "")?.map(|org| org.get().id), Some(0), "an empty key reads back");
        Ok(())
    })
}

/// What one tree should hold: each stored key, with its value where it's worked out here
type Expected = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// What every tree should hold, as the store's entries place each part
struct Layout {
    meta: MetaRecords,
    trees: BTreeMap<String, Expected>,
}

impl Layout {
    /// Expects the row `body` → `value` in the part `part`, stored where its entry says, behind its id in `shared`
    fn row(&mut self, part: &str, body: &[u8], value: Option<Vec<u8>>) -> Result<()> {
        let entry = self.meta.spaces.get(&format!("test/{part}")).with_context(|| format!("`{part}` has no entry"))?;
        let key = match entry.tree.as_str() {
            "shared" => [&entry.id.to_be_bytes()[..], body].concat(),
            _ => body.to_vec(),
        };
        self.trees.entry(entry.tree.clone()).or_default().insert(key, value);
        Ok(())
    }

    /// Expects a blob of `bytes` under `key` in the large blob parts `parts`, whose blob id only the stored manifest
    /// knows
    fn blob(&mut self, parts: &str, key: &[u8], bytes: &[u8], stored: &BTreeMap<String, Rows>) -> Result<()> {
        let entry = &self.meta.spaces[&format!("test/{parts}.manifests")];
        let manifest_key = [&entry.id.to_be_bytes()[..], key].concat();
        let manifest = stored["shared"]
            .iter()
            .find(|(stored_key, _)| *stored_key == manifest_key)
            .map(|(_, value)| value.clone())
            .with_context(|| format!("`{parts}` has no manifest under {key:?}"))?;
        let blob_id: [u8; 16] = manifest[..16].try_into()?;
        let chunk = ChunkSize::MIN.get();
        let expected_manifest = [&blob_id[..], &(bytes.len() as u64).to_be_bytes(), &chunk.to_be_bytes()].concat();
        self.row(&format!("{parts}.manifests"), key, Some(expected_manifest))?;
        for (index, piece) in bytes.chunks(chunk as usize).enumerate() {
            let chunk_key = [&blob_id[..], &(index as u32).to_be_bytes()].concat();
            self.row(&format!("{parts}.chunks"), &chunk_key, Some(piece.to_vec()))?;
        }
        Ok(())
    }
}

/// What a search space stores for a document's part: its head and part under `documents`, and each of its terms
/// before them under `postings`
fn search_rows(layout: &mut Layout, document: &[u8], part: &[u8], text: &str) -> Result<()> {
    let body = [&(document.len() as u16).to_be_bytes()[..], document, part].concat();
    layout.row("search.documents", &body, None)?;
    for term in tokenize(text, DEFAULT_MIN_TOKEN_LENGTH) {
        layout.row("search.postings", &[term.as_bytes(), &[0], &body].concat(), None)?;
    }
    Ok(())
}

/// A `holds` value: the key's length, then each reason in its own rkyv buffer, all in one
fn hold(key_len: usize, reasons: &[u32]) -> Result<Vec<u8>> {
    let reasons: Vec<Vec<u8>> = reasons.iter().map(|reason| Ok(Rkyv::serialize(reason)?.to_vec())).collect::<Result<_>>()?;
    Ok([&(key_len as u16).to_be_bytes()[..], &Rkyv::serialize(&reasons)?].concat())
}

#[test]
fn every_part_of_every_kind_stores_its_keys_bare_behind_its_id_or_alone_in_its_tree() -> Result<()> {
    let store = TempStore::new()?;
    fill(&store)?;
    let raw = store.raw()?;
    let stored = raw.dump()?;
    let mut layout = Layout {
        meta: raw.meta()?,
        trees: BTreeMap::new(),
    };

    for (contact, at, text) in NOTES {
        let value = Rkyv::serialize(&note(text))?.to_vec();
        layout.row("notes", &encode_key(&note_key(contact, at)), Some(value.clone()))?;
        layout.row("dedicated_notes", &encode_key(&note_key(contact, at)), Some(value))?;
    }
    for name in TAGS {
        layout.row("tags", &encode_key(&tag(name)), Some(name.as_bytes().to_vec()))?;
        layout.row("dedicated_tags", &encode_key(&tag(name)), Some(name.as_bytes().to_vec()))?;
    }
    for (name, org) in NAMES {
        let target = encode_key(&OrgKeyV1 {
            id: org,
        });
        layout.row("names", name.as_bytes(), Some(target.clone()))?;
        if !name.is_empty() {
            layout.row("dedicated_names", name.as_bytes(), Some(target))?;
        }
    }
    for (id, len) in BLOBS {
        layout.blob("blobs", &encode_key(&contact(id)), &blob(len), &stored)?;
    }
    let (first, second) = (DOCUMENTS[0], DOCUMENTS[1]);
    search_rows(&mut layout, &encode_key(&note_key(first.0, first.1)), &[], first.2)?;
    let document = encode_key(&note_key(second.0, second.1));
    search_rows(&mut layout, &document, &[], second.2)?;
    search_rows(&mut layout, &document, &encode_key(&1u8), "kiwis")?;
    layout.blob("files.blobs", &FILE, &blob(5), &stored)?;
    layout.blob("files.originals", &FILE, &blob(70_000), &stored)?;
    for (holder, reasons) in [(3, &[9][..]), (4, &[1, 2])] {
        let holder = encode_key(&contact(holder));
        layout.row("files.holds", &[&FILE[..], &holder].concat(), Some(hold(FILE.len(), reasons)?))?;
        layout.row("files.held", &[&holder[..], &FILE].concat(), Some((holder.len() as u16).to_be_bytes().to_vec()))?;
    }

    let mut problems = Vec::new();
    for (tree, rows) in &stored {
        if tree == "meta" {
            continue;
        }
        let expected = layout.trees.remove(tree).unwrap_or_default();
        let keys: Vec<&Vec<u8>> = rows.iter().map(|(key, _)| key).collect();
        let expected_keys: Vec<&Vec<u8>> = expected.keys().collect();
        if keys != expected_keys {
            problems.push(format!("`{tree}` holds the keys {keys:?}, not {expected_keys:?}"));
            continue;
        }
        for ((key, value), expected) in rows.iter().zip(expected.values()) {
            if expected.as_ref().is_some_and(|expected| expected != value) {
                problems.push(format!("`{tree}` holds {value:?} under {key:?}, not {expected:?}"));
            }
        }
    }
    problems.extend(layout.trees.keys().map(|tree| format!("`{tree}` should hold rows, but doesn't exist")));
    problems.extend(raw.audit()?);
    assert_none("the layout", &problems);
    Ok(())
}

#[test]
fn every_part_is_recorded_as_its_spaces_type_in_the_tree_its_placement_names() -> Result<()> {
    let store = TempStore::new()?;
    drop(store.open::<Solo<Every>>()?);
    let meta = store.raw()?.meta()?;
    let large = |name: &str| [format!("{name}.chunks"), format!("{name}.manifests"), format!("{name}.staging")];
    let mut expected: BTreeMap<String, (u128, &str, bool)> = BTreeMap::new();
    let mut space = |names: Vec<String>, hash: u128, type_name: &'static str, dedicated: &[&str]| {
        for name in names {
            let own_tree = dedicated.iter().any(|part| name.ends_with(part));
            expected.insert(format!("test/{name}"), (hash, type_name, own_tree));
        }
    };
    space(vec!["notes".into()], Notes::HASH, "RkyvSpace<NoteKeyV1, NoteV1>", &[]);
    space(vec!["dedicated_notes".into()], Notes::HASH, "RkyvSpace<NoteKeyV1, NoteV1>", &["notes"]);
    space(vec!["tags".into()], Tags::HASH, "StoreSpace<TagKeyV1, Slice>", &[]);
    space(vec!["dedicated_tags".into()], Tags::HASH, "StoreSpace<TagKeyV1, Slice>", &["tags"]);
    space(vec!["names".into()], Names::HASH, "AliasSpace<String, OrgKeyV1>", &[]);
    space(vec!["dedicated_names".into()], Names::HASH, "AliasSpace<String, OrgKeyV1>", &["names"]);
    space(large("blobs").to_vec(), Blobs::HASH, "LargeBlobSpace<ContactKeyV1>", &[".chunks"]);
    space(vec!["search.documents".into(), "search.postings".into()], Search::HASH, "SearchSpace<NoteKeyV1>", &[]);
    let mut files: Vec<String> = ["files.held".into(), "files.holds".into()].into();
    files.extend(large("files.blobs"));
    files.extend(large("files.originals"));
    space(files, Files::HASH, "HeldBlobSpace<[u8; 16], ContactKeyV1, u32>", &[".chunks"]);

    let mut problems = Vec::new();
    for (name, entry) in &meta.spaces {
        let Some((hash, type_name, own_tree)) = expected.remove(name) else {
            problems.push(format!("`{name}` is recorded, but no part has that name"));
            continue;
        };
        let tree = match own_tree {
            true => format!("space#{}", entry.id),
            false => "shared".to_owned(),
        };
        let recorded = (entry.hash, entry.type_name.as_str(), entry.tree.as_str(), entry.derived_by.as_deref());
        if recorded != (hash, type_name, tree.as_str(), None) {
            problems.push(format!("`{name}` is recorded as {recorded:?}, not {:?}", (hash, type_name, tree, None::<&str>)));
        }
    }
    problems.extend(expected.keys().map(|name| format!("`{name}` isn't recorded")));
    assert_none("the entries", &problems);
    Ok(())
}
