//! Whole-store scenarios the suites run at the sizes they pick, each returning what it found wrong.

use anyhow::Result;
use easy_rkyv::TrustedRkyvImpl;
use migrateable::HashedTypeDef;

use super::store::{Raw, TempStore};
use super::world::{WorldV1, contact, notes};
use crate::database::StageSpace;
use crate::prelude::*;
use crate::{BackupProgress, Database, NoTx, Placement, RkyvSpace};

#[derive(
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
    HashedTypeDef,
    zerompk::ToMessagePack,
    zerompk::FromMessagePack,
    specta::Type,
)]
pub struct Payload {
    id: [u8; 16],
    bytes: Vec<u8>,
}

type PayloadSpace = RkyvSpace<[u8; 16], Payload>;

/// The id of the `entry`th row of the `space`th space
fn id(space: usize, entry: usize) -> [u8; 16] {
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&(space as u64).to_be_bytes());
    id[8..].copy_from_slice(&(entry as u64).to_be_bytes());
    id
}

/// The bytes the row `id` holds
fn bytes(id: &[u8; 16], len: usize) -> Vec<u8> {
    let seed = id[15].wrapping_add(id[7]);
    (0..len).map(|j| seed.wrapping_add(j as u8)).collect()
}

/// Opens `store` with `count` spaces, `space000/data` and on
fn open_spaces(store: &TempStore, count: usize) -> Result<Database<Vec<PayloadSpace>>> {
    Database::open_staged(
        store.config(),
        |init| {
            (0..count)
                .map(|i| PayloadSpace::stage(&mut init.group(&format!("space{i:03}")), "data", Placement::Shared))
                .collect()
        },
        || Ok(()),
    )
}

/// Puts `entries` rows of `len` bytes in each space
fn fill(database: &Database<Vec<PayloadSpace>>, entries: usize, len: usize) -> Result<()> {
    for (i, space) in database.iter().enumerate() {
        let rows = (0..entries).map(|entry| {
            let id = id(i, entry);
            let row = Payload {
                id,
                bytes: bytes(&id, len),
            };
            (id, row)
        });
        super::migrate::seed(database, space, rows)?;
    }
    Ok(())
}

/// A [`WorldV1`] store, closed, with `contacts` contacts and `notes` notes of each of the first ten
pub fn seeded_world(contacts: u32, notes_each: u64) -> Result<TempStore> {
    let store = TempStore::new()?;
    store.with::<WorldV1, _>(|database| {
        super::migrate::seed(database, &database.contacts.contacts, (0..contacts).map(contact))?;
        for id in 0..contacts.min(10) {
            super::migrate::seed(database, &database.contacts.notes, notes(id, notes_each))?;
        }
        Ok(())
    })?;
    Ok(store)
}

/// Fills `total` spaces with `entries` rows of `len` bytes, then opens the store declaring only the first `keep`, which
/// has to fail naming each of the others and write nothing, so that opening it with all of them again finds every row
pub fn undeclared_spaces_keep_their_rows(total: usize, keep: usize, entries: usize, len: usize) -> Result<Vec<String>> {
    let store = TempStore::new()?;
    fill(&open_spaces(&store, total)?, entries, len)?;
    let before = store.dump()?;

    let mut problems = Vec::new();
    let refused = open_spaces(&store, keep).err().map(|error| format!("{error:#}"));
    let undeclared: Vec<String> = (keep..total)
        .map(|i| {
            format!(
                "`space{i:03}/data` is stored but not declared. Add a migration that removes or discards it, or declare it again."
            )
        })
        .collect();
    if refused.as_deref() != Some(&undeclared.join("\n")) {
        problems.push(format!("opening with {keep} of the {total} spaces gave {refused:?}"));
    }
    if store.dump()? != before {
        problems.push("the refused open wrote to the store".to_owned());
    }

    let database = open_spaces(&store, total)?;
    let ids: Vec<u16> = database.iter().map(|space| space.raw().id()).collect();
    let mut stored_ids: Vec<u16> = Vec::new();
    for (key, _) in Raw::of(&database).rows("shared")? {
        let id = u16::from_be_bytes([key[0], key[1]]);
        if stored_ids.last() != Some(&id) {
            stored_ids.push(id);
        }
    }
    if stored_ids != ids {
        problems.push(format!("`shared` holds the ids {stored_ids:?}, but the spaces have {ids:?}"));
    }
    for (i, space) in database.iter().enumerate() {
        let mut seen = 0;
        for row in space.iter(&NoTx) {
            let row = row?.1.deserialize()?;
            if row.bytes != bytes(&row.id, len) || row.id[..8] != (i as u64).to_be_bytes() {
                problems.push(format!("space {i} holds a row that isn't its own: {:?}", row.id));
            }
            seen += 1;
        }
        if seen != entries {
            problems.push(format!("space {i} holds {seen} rows, not {entries}"));
        }
    }
    Ok(problems)
}

/// Fills `spaces` spaces with `entries` rows of `len` bytes, backs the store up, and compares every keyspace of the
/// archive, unpacked, with the store's own
pub fn a_backup_holds_every_row(spaces: usize, entries: usize, len: usize) -> Result<Vec<String>> {
    let store = TempStore::new()?;
    let database = open_spaces(&store, spaces)?;
    fill(&database, entries, len)?;
    let work = store.root().join("work");
    let (staging, archives) = (work.join("staging"), work.join("archives"));
    std::fs::create_dir_all(&staging)?;
    std::fs::create_dir_all(&archives)?;
    let name = database.create_backup(&staging, &archives, &BackupProgress::default())?;

    let restored = store.root().join("restored");
    let archive = std::fs::File::open(store.backups().join(name))?;
    tar::Archive::new(zstd::stream::read::Decoder::new(archive)?).unpack(&restored)?;
    let original = Raw::of(&database).dump()?;
    let restored = Raw::open(&restored)?.dump()?;

    let mut problems = Vec::new();
    if original.keys().ne(restored.keys()) {
        problems.push(format!(
            "the archive has {:?}, not {:?}",
            restored.keys().collect::<Vec<_>>(),
            original.keys().collect::<Vec<_>>()
        ));
    }
    for (name, rows) in &original {
        if restored.get(name) != Some(rows) {
            problems.push(format!("`{name}` differs in the archive"));
        }
    }
    Ok(problems)
}
