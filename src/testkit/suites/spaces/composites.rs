//! Every read and write of the composite spaces, large blobs, held blobs and search, against a model the rng drives
//!
//! Each runs beside a neighbour of its own kind, and every part's raw rows are compared with the model, so an orphaned
//! chunk, a hold without its mirror or a stale posting shows.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use easy_rkyv::Rkyv;
use kerros::testkit::world::{Solo, chunks};
use kerros::testkit::{Raw, Rng, TempStore, assert_none, env_or, seed};
use kerros::{
    BlobWriteTx, ChunkSize, DEFAULT_MIN_TOKEN_LENGTH, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx, SearchSpace,
    SpaceGroup, StagedBlob, Variant, tokenize,
};

type Blobs = LargeBlobSpace<u32>;
type Files = HeldBlobSpace<u32, u16, u8>;
type Search = SearchSpace<u32>;

fn held() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![Variant::new("blobs"), Variant::new("originals")],
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
struct Composites {
    #[space(options = chunks())]
    blobs: Blobs,
    #[space(options = chunks())]
    other_blobs: Blobs,
    #[space(options = held())]
    files: Files,
    search: Search,
    other_search: Search,
}

const KEYS: u32 = 6;
const HOLDERS: u16 = 4;
const REASONS: u8 = 3;
const WORDS: [&str; 6] = ["apple", "banana", "cherry", "damson", "elder", "fig"];

/// Sizes at and around the chunk sizes, which pick a blob's chunk boundaries
fn size(rng: &mut Rng) -> usize {
    *rng.pick(&[0, 1, 1_000, 65_535, 65_536, 65_537, 131_072, 200_000], "size")
}

fn chunk_size(rng: &mut Rng) -> ChunkSize {
    *rng.pick(&[ChunkSize::MIN, ChunkSize::new(128 * 1024).expect("in bounds")], "chunk size")
}

fn bytes(rng: &mut Rng) -> Vec<u8> {
    let len = size(rng);
    let start = rng.range(0..=255, "first byte") as u8;
    (0..len).map(|index| start.wrapping_add((index % 251) as u8)).collect()
}

/// What a large blob space holds: each key's bytes
type BlobModel = BTreeMap<u32, Vec<u8>>;

/// What a held blob space holds: each blob's variants, and each hold's reasons in the order they were added
#[derive(Clone, Default)]
struct HeldModel {
    blobs: BTreeMap<u32, [Option<Vec<u8>>; 2]>,
    holds: BTreeMap<(u32, u16), Vec<u8>>,
}

impl HeldModel {
    fn add_reason(&mut self, key: u32, holder: u16, reason: u8) {
        let reasons = self.holds.entry((key, holder)).or_default();
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }

    /// Drops every hold left without a reason, and every blob left without a hold
    fn settle(&mut self) {
        self.holds.retain(|_, reasons| !reasons.is_empty());
        let held: BTreeSet<u32> = self.holds.keys().map(|(key, _)| *key).collect();
        self.blobs.retain(|key, _| held.contains(key));
    }
}

/// Every model the run keeps, as committed
#[derive(Clone, Default)]
struct Models {
    blobs: BlobModel,
    other_blobs: BlobModel,
    files: HeldModel,
    search: BTreeMap<u32, String>,
    other_search: BTreeMap<u32, String>,
}

/// Stages `bytes` whole, or through a partial blob a chunk at a time, checking what it reads back as it goes
fn stage(space: &Blobs, bytes: &[u8], rng: &mut Rng) -> Result<StagedBlob> {
    let chunk_size = chunk_size(rng);
    if rng.chance(50, "staged whole") {
        return space.stage(bytes, chunk_size);
    }
    let mut partial = space.start_partial(chunk_size)?;
    for chunk in bytes.chunks(chunk_size.get() as usize) {
        ensure!(space.append_partial(&mut partial, chunk)?, "a chunk wasn't added to its own space's partial blob");
        if rng.chance(10, "tries a chunk that can't come next") {
            ensure!(space.append_partial(&mut partial, &[]).is_err(), "an empty chunk was added");
        }
    }
    ensure!(space.read_partial(&partial)?.as_deref() == Some(bytes), "the partial blob doesn't read back");
    space.finish_partial(partial)?.context("a partial blob of its own space didn't finish")
}

/// A write picked, and its blobs staged, before its transaction opens, since a transaction only sees the blobs staged
/// before it
enum Write {
    Commit {
        other: bool,
        key: u32,
        bytes: Vec<u8>,
        staged: StagedBlob,
    },
    Remove {
        other: bool,
        key: u32,
    },
    CommitHeld {
        key: u32,
        holder: u16,
        reason: u8,
        contents: [Option<Vec<u8>>; 2],
        staged: Vec<StagedBlob>,
    },
    Hold {
        method: usize,
        key: u32,
        holder: u16,
        reason: u8,
        new: u8,
    },
    Index {
        other: bool,
        document: u32,
        text: Option<String>,
    },
}

/// Picks a write to one of the large blob spaces and stages what it commits, or stages a blob and throws it away, or
/// starts a partial one and discards it, either of which has to leave nothing behind
fn plan_blob(space: &Blobs, other: bool, rng: &mut Rng) -> Result<Option<Write>> {
    let key = rng.range(0..u64::from(KEYS), "key") as u32;
    Ok(match rng.below(4, "blob write") {
        0 | 1 => {
            let bytes = bytes(rng);
            let staged = stage(space, &bytes, rng)?;
            Some(Write::Commit {
                other,
                key,
                bytes,
                staged,
            })
        }
        2 => Some(Write::Remove {
            other,
            key,
        }),
        _ => {
            match rng.chance(50, "a partial blob") {
                true => {
                    let mut partial = space.start_partial(ChunkSize::MIN)?;
                    space.append_partial(&mut partial, &[1; 10])?;
                    space.discard_partial(partial)?;
                }
                false => drop(stage(space, &bytes(rng), rng)?),
            }
            None
        }
    })
}

/// Picks a write to the held blob space, staging one variant or both for a commit
fn plan_held(space: &Files, rng: &mut Rng) -> Result<Write> {
    let key = rng.range(0..u64::from(KEYS), "key") as u32;
    let holder = rng.range(0..u64::from(HOLDERS), "holder") as u16;
    let reason = rng.range(0..u64::from(REASONS), "reason") as u8;
    let method = rng.below(6, "held write");
    if method > 1 {
        let new = rng.range(0..u64::from(REASONS), "new reason") as u8;
        return Ok(Write::Hold {
            method,
            key,
            holder,
            reason,
            new,
        });
    }
    let which = match rng.below(3, "variants") {
        0 => [true, false],
        1 => [false, true],
        _ => [true, true],
    };
    let variants = [Variant::new("blobs"), Variant::new("originals")];
    let mut staged = Vec::new();
    let mut contents: [Option<Vec<u8>>; 2] = [None, None];
    for (index, wanted) in which.into_iter().enumerate() {
        if wanted {
            let bytes = bytes(rng);
            staged.push(space.stage(variants[index], &bytes, ChunkSize::MIN)?);
            contents[index] = Some(bytes);
        }
    }
    Ok(Write::CommitHeld {
        key,
        holder,
        reason,
        contents,
        staged,
    })
}

fn plan(spaces: &Composites, rng: &mut Rng) -> Result<Option<Write>> {
    Ok(match rng.below(5, "space") {
        0 => plan_blob(&spaces.blobs, false, rng)?,
        1 => plan_blob(&spaces.other_blobs, true, rng)?,
        2 => Some(plan_held(&spaces.files, rng)?),
        which => Some(Write::Index {
            other: which == 4,
            document: rng.range(0..u64::from(KEYS), "document") as u32,
            text: rng.chance(75, "indexed").then(|| text(rng)),
        }),
    })
}

/// Makes `write` in `tx`, checking what it returns against the models as they stand in the transaction, and applies
/// it to them
fn apply(spaces: &Composites, tx: &mut BlobWriteTx, models: &mut Models, write: Write) -> Result<()> {
    match write {
        Write::Commit {
            other,
            key,
            bytes,
            staged,
        } => {
            let (space, model) = match other {
                false => (&spaces.blobs, &mut models.blobs),
                true => (&spaces.other_blobs, &mut models.other_blobs),
            };
            let committed = space.commit(tx, key, &staged)?;
            ensure!(committed != model.contains_key(&key), "`commit` under {key} returned {committed}");
            model.entry(key).or_insert(bytes);
        }
        Write::Remove {
            other,
            key,
        } => {
            let (space, model) = match other {
                false => (&spaces.blobs, &mut models.blobs),
                true => (&spaces.other_blobs, &mut models.other_blobs),
            };
            let removed = space.remove(tx, key)?;
            ensure!(removed == model.remove(&key).is_some(), "`remove` of {key} returned {removed}");
        }
        Write::CommitHeld {
            key,
            holder,
            reason,
            contents,
            staged,
        } => {
            let model = &mut models.files;
            let exists = model.blobs.contains_key(&key);
            let staged: Vec<&StagedBlob> = staged.iter().collect();
            let new = spaces.files.commit_held(tx, key, &staged, holder, reason)?;
            ensure!(new != exists, "`commit_held` under {key} returned {new} with the blob there: {exists}");
            model.blobs.entry(key).or_insert(contents);
            model.add_reason(key, holder, reason);
        }
        Write::Hold {
            method,
            key,
            holder,
            reason,
            new,
        } => hold(&spaces.files, tx, &mut models.files, method, (key, holder, reason, new))?,
        Write::Index {
            other,
            document,
            text,
        } => {
            let (space, model) = match other {
                false => (&spaces.search, &mut models.search),
                true => (&spaces.other_search, &mut models.other_search),
            };
            match text {
                Some(text) => {
                    space.index_document(tx, document, &text)?;
                    model.insert(document, text);
                }
                None => {
                    space.remove_document(tx, document)?;
                    model.remove(&document);
                }
            }
        }
    }
    Ok(())
}

fn check_blobs(name: &str, space: &Blobs, model: &BlobModel, rng: &mut Rng) -> Result<()> {
    for key in 0..KEYS {
        let stored = model.get(&key);
        ensure!(space.contains_key(&NoTx, key)? == stored.is_some(), "`{name}`: `contains_key` of {key}");
        ensure!(space.size_of(&NoTx, key)? == stored.map(|bytes| bytes.len() as u64), "`{name}`: `size_of` of {key}");
        ensure!(space.read_all(&NoTx, key)?.as_ref() == stored, "`{name}`: {key} doesn't read back");
        if let (Some(bytes), Some(mut reader)) = (stored, space.reader(&NoTx, key)?) {
            let offset = rng.range(0..=bytes.len() as u64, "offset") as usize;
            let within = reader.seek(offset as u64);
            let mut read = Vec::new();
            for chunk in reader {
                read.extend_from_slice(&chunk?);
            }
            ensure!(read.get(within..) == bytes.get(offset..), "`{name}`: {key} read from {offset} isn't its tail");
        }
    }
    Ok(())
}

/// `hold`, `release`, `rehold` or `release_all`, by `method`, checked against the model and applied to it
fn hold(
    space: &Files,
    tx: &mut BlobWriteTx,
    model: &mut HeldModel,
    method: usize,
    (key, holder, reason, new): (u32, u16, u8, u8),
) -> Result<()> {
    let exists = model.blobs.contains_key(&key);
    match method {
        2 => {
            let held = space.hold(tx, key, holder, reason)?;
            ensure!(held == exists, "`hold` of {key} returned {held}");
            if exists {
                model.add_reason(key, holder, reason);
            }
        }
        3 => {
            let released = space.release(tx, key, holder, &reason)?;
            let reasons = model.holds.entry((key, holder)).or_default();
            let had = reasons.contains(&reason);
            reasons.retain(|kept| *kept != reason);
            ensure!(released == had, "`release` of {key} by {holder} for {reason} returned {released}");
        }
        4 => {
            let reheld = space.rehold(tx, key, holder, &reason, new)?;
            ensure!(reheld == exists, "`rehold` of {key} returned {reheld}");
            if exists && reason != new {
                let reasons = model.holds.entry((key, holder)).or_default();
                reasons.retain(|kept| *kept != reason);
                if !reasons.contains(&new) {
                    reasons.push(new);
                }
            }
        }
        _ => {
            space.release_all(tx, holder)?;
            model.holds.retain(|(_, kept), _| *kept != holder);
        }
    }
    model.settle();
    Ok(())
}

fn check_held(space: &Files, model: &HeldModel) -> Result<()> {
    let variants = [Variant::new("blobs"), Variant::new("originals")];
    for key in 0..KEYS {
        let holds: Vec<(u16, Vec<u8>)> =
            space.holds(&NoTx, key)?.into_iter().map(|(holder, reasons)| (holder.get(), reasons)).collect();
        let expected: Vec<(u16, Vec<u8>)> = model
            .holds
            .iter()
            .filter(|((held, _), _)| *held == key)
            .map(|((_, holder), reasons)| (*holder, reasons.clone()))
            .collect();
        ensure!(holds == expected, "`holds` of {key} is {holds:?}, not {expected:?}");
        let contents = model.blobs.get(&key);
        for (index, variant) in variants.iter().enumerate() {
            let bytes = contents.and_then(|contents| contents[index].as_ref());
            ensure!(space.size_of(&NoTx, key, *variant)? == bytes.map(|bytes| bytes.len() as u64), "`size_of` of {key}, {index}");
            let read = space.reader(&NoTx, key, *variant)?.map(|reader| reader.collect::<Result<Vec<_>>>()).transpose()?;
            let read = read.map(|chunks| chunks.concat());
            ensure!(read.as_ref() == bytes, "variant {index} of {key} doesn't read back");
        }
    }
    for holder in 0..HOLDERS {
        let held: Vec<(u32, Vec<u8>)> =
            space.held_by(&NoTx, holder)?.into_iter().map(|(key, reasons)| (key.get(), reasons)).collect();
        let expected: Vec<(u32, Vec<u8>)> = model
            .holds
            .iter()
            .filter(|((_, kept), _)| *kept == holder)
            .map(|((key, _), reasons)| (*key, reasons.clone()))
            .collect();
        ensure!(held == expected, "`held_by` of {holder} is {held:?}, not {expected:?}");
    }
    Ok(())
}

fn text(rng: &mut Rng) -> String {
    let words = rng.below(4, "words");
    (0..words).map(|_| *rng.pick(&WORDS, "word")).collect::<Vec<_>>().join(" ")
}

fn check_search(name: &str, space: &Search, model: &BTreeMap<u32, String>) -> Result<()> {
    for word in WORDS {
        let terms = tokenize(word, DEFAULT_MIN_TOKEN_LENGTH);
        let mut found: Vec<u32> = space.search(&NoTx, word)?.iter().map(|key| key.get()).collect();
        found.sort_unstable();
        let expected: Vec<u32> = model
            .iter()
            .filter(|(_, text)| terms.is_subset(&tokenize(text, DEFAULT_MIN_TOKEN_LENGTH)))
            .map(|(document, _)| *document)
            .collect();
        ensure!(found == expected, "`{name}`: a search for {word} found {found:?}, not {expected:?}");
    }
    Ok(())
}

/// Every problem in the raw parts of the large blob parts `parts`, against the blobs they should hold by key
fn blob_parts(raw: &Raw, parts: &str, blobs: &BTreeMap<Vec<u8>, &Vec<u8>>) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    let manifests = raw.space_rows(&format!("test/{parts}.manifests"))?;
    let keys: Vec<&Vec<u8>> = manifests.iter().map(|(key, _)| key).collect();
    if keys != blobs.keys().collect::<Vec<_>>() {
        problems.push(format!("`{parts}` has manifests under {keys:x?}, not {:x?}", blobs.keys().collect::<Vec<_>>()));
    }
    let mut expected_chunks = Vec::new();
    for (key, manifest) in &manifests {
        let blob_id = &manifest[..16];
        let len = u64::from_be_bytes(manifest[16..24].try_into()?);
        let chunk_size = u32::from_be_bytes(manifest[24..28].try_into()?);
        let Some(bytes) = blobs.get(key) else {
            continue;
        };
        if len != bytes.len() as u64 {
            problems.push(format!("`{parts}`'s manifest under {key:x?} records {len} bytes, not {}", bytes.len()));
        }
        for (index, chunk) in bytes.chunks(chunk_size as usize).enumerate() {
            expected_chunks.push(([blob_id, &(index as u32).to_be_bytes()].concat(), chunk.to_vec()));
        }
    }
    expected_chunks.sort();
    let stored_chunks = raw.space_rows(&format!("test/{parts}.chunks"))?;
    if stored_chunks != expected_chunks {
        let ids =
            |rows: &[(Vec<u8>, Vec<u8>)]| rows.iter().map(|(key, value)| (key[16..].to_vec(), value.len())).collect::<Vec<_>>();
        problems.push(format!(
            "`{parts}` holds the chunks {:?}, not {:?}, as (index, length)",
            ids(&stored_chunks),
            ids(&expected_chunks)
        ));
    }
    let staging = raw.space_rows(&format!("test/{parts}.staging"))?;
    if !staging.is_empty() {
        problems.push(format!("`{parts}` still stages {} blobs", staging.len()));
    }
    Ok(problems)
}

fn search_parts(raw: &Raw, name: &str, model: &BTreeMap<u32, String>) -> Result<Vec<String>> {
    let mut documents = BTreeSet::new();
    let mut postings = BTreeSet::new();
    for (document, text) in model {
        let terms = tokenize(text, DEFAULT_MIN_TOKEN_LENGTH);
        if terms.is_empty() {
            continue;
        }
        let head = [&4u16.to_be_bytes()[..], &document.to_be_bytes()].concat();
        for term in terms {
            postings.insert([term.as_bytes(), &[0], &head].concat());
        }
        documents.insert(head);
    }
    let keys = |part: &str| -> Result<BTreeSet<Vec<u8>>> {
        Ok(raw.space_rows(&format!("test/{name}.{part}"))?.into_iter().map(|(key, _)| key).collect())
    };
    let mut problems = Vec::new();
    if keys("documents")? != documents {
        problems.push(format!("`{name}` holds the documents {:x?}, not {documents:x?}", keys("documents")?));
    }
    if keys("postings")? != postings {
        problems.push(format!(
            "`{name}` holds {} postings, not the {} its documents have",
            keys("postings")?.len(),
            postings.len()
        ));
    }
    Ok(problems)
}

fn held_parts(raw: &Raw, model: &HeldModel) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for (index, variant) in ["blobs", "originals"].into_iter().enumerate() {
        let blobs: BTreeMap<Vec<u8>, &Vec<u8>> = model
            .blobs
            .iter()
            .filter_map(|(key, contents)| Some((key.to_be_bytes().to_vec(), contents[index].as_ref()?)))
            .collect();
        problems.extend(blob_parts(raw, &format!("files.{variant}"), &blobs)?);
    }
    let mut holds = Vec::new();
    let mut held = Vec::new();
    for ((key, holder), reasons) in &model.holds {
        let (key, holder) = (key.to_be_bytes(), holder.to_be_bytes());
        let reasons: Vec<Vec<u8>> = reasons.iter().map(|reason| Ok(Rkyv::serialize(reason)?.to_vec())).collect::<Result<_>>()?;
        holds.push(([&key[..], &holder].concat(), [&4u16.to_be_bytes()[..], &Rkyv::serialize(&reasons)?].concat()));
        held.push(([&holder[..], &key].concat(), 2u16.to_be_bytes().to_vec()));
    }
    held.sort();
    if raw.space_rows("test/files.holds")? != holds {
        problems.push(format!("`files.holds` isn't the model's {holds:x?}"));
    }
    if raw.space_rows("test/files.held")? != held {
        problems.push(format!("`files.held` doesn't mirror the holds as {held:x?}"));
    }
    Ok(problems)
}

/// The blobs of a large blob space's model by their keys' stored bytes
fn by_key(model: &BlobModel) -> BTreeMap<Vec<u8>, &Vec<u8>> {
    model.iter().map(|(key, bytes)| (key.to_be_bytes().to_vec(), bytes)).collect()
}

fn run(rounds: usize) -> Result<()> {
    let store = TempStore::new()?;
    let mut rng = Rng::new(seed());
    let mut models = Models::default();
    let mut db = store.open::<Solo<Composites>>()?;
    for round in 0..rounds {
        rng.step(format!("round {round}"));
        if rng.chance(3, "reopen") {
            drop(db);
            db = store.open::<Solo<Composites>>()?;
        }
        let spaces = &db.test;
        let mut pending = models.clone();
        let planned: Result<Vec<Write>> =
            (0..=rng.below(5, "writes")).filter_map(|_| plan(spaces, &mut rng).transpose()).collect();
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        let written =
            planned.and_then(|writes| writes.into_iter().try_for_each(|write| apply(spaces, &mut tx, &mut pending, write)));
        if let Err(error) = written {
            panic!("{}", rng.report(format!("{error:#}")));
        }
        match rng.chance(15, "dropped") {
            true => drop(tx),
            false => {
                tx.commit()??;
                models = pending;
            }
        }
        let checked: Result<()> = (|| {
            check_blobs("blobs", &spaces.blobs, &models.blobs, &mut rng)?;
            check_blobs("other_blobs", &spaces.other_blobs, &models.other_blobs, &mut rng)?;
            check_held(&spaces.files, &models.files)?;
            check_search("search", &spaces.search, &models.search)?;
            check_search("other_search", &spaces.other_search, &models.other_search)
        })();
        if let Err(error) = checked {
            panic!("{}", rng.report(format!("{error:#}")));
        }
    }
    drop(db);

    let raw = store.raw()?;
    let mut problems = blob_parts(&raw, "blobs", &by_key(&models.blobs))?;
    problems.extend(blob_parts(&raw, "other_blobs", &by_key(&models.other_blobs))?);
    problems.extend(held_parts(&raw, &models.files)?);
    problems.extend(search_parts(&raw, "search", &models.search)?);
    problems.extend(search_parts(&raw, "other_search", &models.other_search)?);
    problems.extend(raw.audit()?);
    assert_none("the composite parts as stored", &problems);
    Ok(())
}

#[test]
fn every_read_and_write_of_every_composite_space_matches_a_model() -> Result<()> {
    run(env_or("TESTKIT_ROUNDS", 150))
}

#[test]
#[ignore = "stress"]
fn stress_every_read_and_write_of_every_composite_space_matches_a_model() -> Result<()> {
    run(env_or("TESTKIT_ROUNDS", 3_000))
}

#[test]
fn regression_a_blob_staged_after_its_transaction_opened_is_refused_saying_so_and_commits_in_the_next() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Composites>, _>(|db| {
        let blobs = &db.test.blobs;
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        let staged = blobs.stage(b"late", ChunkSize::MIN)?;
        let refused = format!("{:#}", blobs.commit(&mut tx, 1, &staged).expect_err("the transaction can't see the blob"));
        assert!(refused.contains("staged after this transaction began"), "{refused}");
        drop(tx);

        // The blob is still staged, so a transaction begun since commits it
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        assert!(blobs.commit(&mut tx, 1, &staged)?);
        tx.commit()??;
        assert_eq!(blobs.read_all(&NoTx, 1)?.as_deref(), Some(&b"late"[..]));

        // Committed, it's refused as committed
        let mut tx = BlobWriteTx::new(db.write_tx()?);
        let refused = format!("{:#}", blobs.commit(&mut tx, 2, &staged).expect_err("it was committed"));
        assert!(refused.contains("already committed or discarded"), "{refused}");
        Ok(())
    })?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}
