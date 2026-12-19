*Kerros* _(Finnish: "Layer")_ is a schema-driven storage layer over [fjall](https://github.com/fjall-rs/fjall), written in Rust.
It features:

- Typed spaces declared in one schema struct, which every open checks the store against
- Zero-copy reads of rkyv values, and keys scanned by their leading fields
- `Slot` and `Flag` spaces of one value, read and written without a key
- Typed migrations, checked at compile time and run at startup
- Derived spaces, rebuilt by the app instead of migrated
- Backups into `.tar.zst` archives while the store keeps serving
- Large blobs streamed in chunks, and blobs kept alive by holds
- Spaces sharing one keyspace, or each in a keyspace of its own
- Full-text search spaces (optional)
- An HTTP API to browse and edit every space (optional)

It is not:

- A standalone database server
- A relational database or query engine
- A schemaless store

## Basic usage

```bash
cargo add kerros --git https://github.com/styris-ame/kerros
```

```rust
use kerros::prelude::*;
use kerros::{Database, DatabaseConfig, NoTx, PersistMode, RkyvSpace, Schema, SpaceGroup};

#[derive(SpaceGroup)]
struct ContactSpaces {
    names: RkyvSpace<u32, String>,
}

// The field names the group's spaces, as `contacts/names`
#[derive(Schema)]
struct Spaces {
    contacts: ContactSpaces,
}

fn main() -> anyhow::Result<()> {
    // Opens the store, or creates it, and checks every space against the schema
    let database = Database::<Spaces>::open(DatabaseConfig::new("data"))?;

    // Every write goes through a transaction
    let mut tx = database.write_tx()?;
    database.contacts.names.insert(&mut tx, 1, &"Ada".to_owned())?;
    database.contacts.names.insert(&mut tx, 2, &"Grace".to_owned())?;
    tx.commit()??;

    // Reads go through a transaction, a snapshot, or `NoTx` for the latest data
    let name = database.contacts.names.get(&NoTx, 1)?;

    // Search by range, backwards
    for row in database.contacts.names.range(&NoTx, 1..=2).rev() {
        let (id, name) = row?;
        // ...
    }

    // Sync the journal to disk
    database.persist(PersistMode::SyncAll)?;
    Ok(())
}
```

## Placement

A space lives in the shared keyspace by default, under a prefix of its own.
`#[space(options = Dedicated::new(memtable_size))]` gives it a keyspace of its own, with its own storage options.
A keyspace's settings are fixed when it's created.
Changing a space's placement copies its rows on the next open.

## Derived spaces

`#[space(derived_by = D)]` marks a space the app rebuilds with the `Derivation` `D`, such as a search index.
It needs no migration. Stored as another type it's emptied, and no longer declared it's dropped.
`Database::pending_rebuilds` lists each derivation owed a rebuild until the app clears it.

## Backups

`Database::create_backup` packs a snapshot of the store into a `.tar.zst` archive while it keeps serving, and keeps as many as its `BackupSettings` allow.
With `DatabaseConfig::back_up_before_migrations` set, an open with migrations pending backs the store up first, as `pre-migration-{n}.tar.zst`.

## Overseer

`Overseer`, behind the `overseer` feature, is an HTTP API to browse and edit every space.
The app builds it with `Overseer::builder`, setting a policy per space, and serves `overseer::router` behind its own auth.

## Error handling

Most calls return an `anyhow::Result`, and transactions fjall's `Result`.
An open that refuses says why, and leaves the store as it was.

## Migrations

A migration is a `#[derive(Migration)]` struct of the spaces it touches, listed in the schema's `migrations`.
The schema's history is checked when it compiles, and an open runs the migrations its store hasn't yet.
See the [migrations guide](docs/migrations.md).

```rust
use kerros::{Change, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
    pub email: Option<String>,
}

impl From<ContactV1> for ContactV2 {
    fn from(contact: ContactV1) -> Self {
        Self { name: contact.name, email: None }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddEmails {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, ContactV1>, RkyvSpace<u32, ContactV2>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    contacts: RkyvSpace<u32, ContactV2>,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
pub struct Spaces {
    contacts: ContactSpaces,
}
```

## Feature flags

### derive

The `Schema`, `SpaceGroup`, `Migration` and `SpaceKey` derives.

*Enabled by default.*

### bytes

Uses [`bytes`](https://github.com/tokio-rs/bytes) 1.x as fjall's `Slice` type.

*Enabled by default.*

### lz4

Allows using `LZ4` compression, powered by [`lz4_flex`](https://github.com/PSeitz/lz4_flex).
A store written with it can't be read without it.

*Enabled by default.*

### search

Full-text search spaces, tokenized by [`charabia`](https://github.com/meilisearch/charabia).

*Disabled by default.*

### overseer

The `Overseer` API to browse and edit every space, served over [`axum`](https://github.com/tokio-rs/axum).

*Disabled by default.*

### testkit

The harness, suites and benchmarks kerros is tested with.

*Disabled by default.*

## Stable disk format

The store records the version of its format, and an open refuses a store in a newer one, leaving it as it was.
Keys are encoded with an exact version of [`storekey`](https://github.com/surrealdb/storekey).

## License

All source code is licensed under MIT OR Apache-2.0.
