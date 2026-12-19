//! Request and response bodies of Overseer's routes, as msgpack maps.

use std::borrow::Cow;

use specta::Types;
use specta::datatype::DataType;
use zerompk::{FromMessagePack, Read, ToMessagePack, Value, Write};

use crate::overseer::Grant;

/// Bytes, as msgpack `bin` and a `Uint8Array` in the bindings
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Raw<'a>(pub Cow<'a, [u8]>);

impl Raw<'_> {
    /// Creates owned bytes.
    pub fn owned(bytes: impl Into<Vec<u8>>) -> Raw<'static> {
        Raw(Cow::Owned(bytes.into()))
    }
}

impl ToMessagePack for Raw<'_> {
    fn write<W: Write>(&self, writer: &mut W) -> zerompk::Result<()> {
        writer.write_binary(&self.0)
    }
}

impl<'de: 'a, 'a> FromMessagePack<'de> for Raw<'a> {
    fn read<R: Read<'de>>(reader: &mut R) -> zerompk::Result<Self> {
        Ok(Self(reader.read_binary()?))
    }
}

impl specta::Type for Raw<'_> {
    fn definition(types: &mut Types) -> DataType {
        bytes::Bytes::definition(types)
    }
}

/// Stored data as a schema-less msgpack value, `unknown` in the bindings
///
/// Its type is in `overseer_schema.ts`.
#[derive(Clone, Debug, PartialEq)]
pub struct Data<'a>(pub Value<'a>);

impl ToMessagePack for Data<'_> {
    fn write<W: Write>(&self, writer: &mut W) -> zerompk::Result<()> {
        self.0.write(writer)
    }
}

impl<'de: 'a, 'a> FromMessagePack<'de> for Data<'a> {
    fn read<R: Read<'de>>(reader: &mut R) -> zerompk::Result<Self> {
        Ok(Self(Value::read(reader)?))
    }
}

impl specta::Type for Data<'_> {
    fn definition(types: &mut Types) -> DataType {
        specta_typescript::Unknown::<()>::definition(types)
    }
}

/// Response of `GET /session`
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerSession {
    /// Grant of the request
    pub grant: Grant,
    /// Hash of the schema the server runs
    pub schema_hash: String,
}

/// Scan direction
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ToMessagePack, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub enum OverseerDirection {
    /// Ascending keys
    #[default]
    Forward,
    /// Descending keys
    Backward,
}

/// Request for a page of rows
///
/// Every key is a full key, the stored key without the space's id.
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerScanRequest<'a> {
    /// The previous page's `next`, scanned in the same direction and inside the range
    #[msgpack(default)]
    pub cursor: Option<Raw<'a>>,
    /// Scan direction
    #[msgpack(default)]
    pub dir: OverseerDirection,
    /// Maximum rows
    pub limit: u32,
    /// Prefix every key starts with
    #[msgpack(default)]
    pub prefix: Option<Raw<'a>>,
    /// Inclusive start
    #[msgpack(default)]
    pub from: Option<Raw<'a>>,
    /// Exclusive end
    #[msgpack(default)]
    pub to: Option<Raw<'a>>,
}

/// Request for one row
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerGetRequest<'a> {
    /// Full key of the row
    pub key: Raw<'a>,
    /// If `true`, returns a truncated value in full, up to [`OverseerLimits`](super::OverseerLimits)' limit
    #[msgpack(default)]
    pub full: bool,
}

/// Request for the full key of a typed key
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerKeyRequest<'a> {
    /// Typed key
    pub key: Data<'a>,
}

/// Response to an [`OverseerKeyRequest`]
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerKeyResponse {
    /// Full key
    pub raw: Raw<'static>,
    /// If `true`, a row exists under the key
    pub exists: bool,
}

/// Request to insert a row, answered with 409 `exists` if the row exists
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerInsertRequest<'a> {
    /// Typed key
    pub key: Data<'a>,
    /// Typed value
    pub value: Data<'a>,
}

/// Request to replace a row's value, answered with 409 `stale` if the row changed since it was loaded
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerReplaceRequest<'a> {
    /// Full key of the row
    pub key: Raw<'a>,
    /// Etag of the row as loaded
    pub if_match: Raw<'a>,
    /// Typed value
    pub value: Data<'a>,
}

/// Request to delete a row, answered with 409 `stale` if the row changed since it was loaded
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerDeleteRequest<'a> {
    /// Full key of the row
    pub key: Raw<'a>,
    /// Etag of the row as loaded
    pub if_match: Raw<'a>,
}

/// Response to an insert, replace or delete
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerWriteResponse {
    /// Row as written, or `None` once deleted
    pub row: Option<OverseerRow>,
}

/// Request to flush, rotate or compact a storage
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerMaintenanceRequest {
    /// Name of the storage, as in [`OverseerStorageStats`]
    pub storage: String,
}

/// Response to an [`OverseerMaintenanceRequest`]
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerMaintenanceResponse {
    /// Name of the storage
    pub storage: String,
    /// If `true`, the work continues in the background and shows in `/stats` until done
    pub background: bool,
}

/// Request for a blob's download link
#[derive(Clone, Debug, FromMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerTicketRequest<'a> {
    /// Full key of the blob
    pub key: Raw<'a>,
    /// Variant of a held blob
    #[msgpack(default)]
    pub variant: Option<String>,
    /// If `true`, the download renders in the browser when its [`BlobMeta`](super::BlobMeta) allows it
    #[msgpack(default)]
    pub inline: bool,
}

/// Download link of a blob
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerTicket {
    /// URL relative to the router
    pub url: String,
    /// Expiry in Unix seconds
    pub expires: u64,
}

/// Flags of a row
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerRowFlags {
    /// The key doesn't decode as its type
    pub undecodable_key: bool,
    /// The value doesn't decode as its type, and only `raw` is shown
    pub corrupt_value: bool,
    /// The value is over the space's limit and left out
    pub truncated: bool,
}

/// Row of a space
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerRow {
    /// Full key
    pub key: Raw<'static>,
    /// Typed key, or `None` if it doesn't decode
    #[specta(type = Data<'static>)]
    pub key_value: Option<Data<'static>>,
    /// Typed value, or `None` if corrupt or truncated
    #[specta(type = Data<'static>)]
    pub value: Option<Data<'static>>,
    /// Full key of an alias's target row
    pub target_key: Option<Raw<'static>>,
    /// Stored value of a corrupt row
    pub raw: Option<Raw<'static>>,
    /// Etag, which changes whenever the value does
    pub etag: Raw<'static>,
    /// Size of the stored value, or of every variant of a blob
    pub size: u64,
    /// Flags of the row
    pub flags: OverseerRowFlags,
    /// Error reading the row
    pub error: Option<String>,
}

/// Page of rows
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerPage {
    /// Rows of the page
    pub rows: Vec<OverseerRow>,
    /// Cursor of the next page, or `None` if there is none
    pub next: Option<Raw<'static>>,
    /// If `true`, the scan reached the end of its range
    pub exhausted: bool,
    /// Estimated row count of the space
    pub approx_total: Option<u64>,
}

/// Error response
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerError {
    /// Error code
    pub code: String,
    /// Error message
    pub message: String,
    /// Current row, for an error about a row that changed
    pub current: Option<OverseerRow>,
}

/// Kind of a storage
#[derive(Clone, Debug, PartialEq, Eq, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub enum OverseerStorageKind {
    /// Shared keyspace
    #[msgpack(map)]
    Shared {
        /// Number of spaces in it
        spaces: u32,
    },
    /// Keyspace of a dedicated space
    #[msgpack(map)]
    Dedicated {
        /// Space, as `namespace/name`
        space: String,
        /// Settings that differ from a new `Dedicated`'s, like `Blobs` or `FIFO 512.0 MiB`
        traits: Vec<String>,
    },
    /// kerros's own records
    System,
    /// Keyspace outside the database's layout
    Foreign,
}

/// Stats of a storage
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerStorageStats {
    /// Name, like `shared` or `space#17`
    pub name: String,
    /// Kind of the storage
    pub kind: OverseerStorageKind,
    /// Disk space in bytes
    pub disk_space: u64,
    /// Size of the active memtable in bytes, not yet in `disk_space`
    pub memtable_size: u64,
    /// Approximate row count, including removed rows and old values until compaction
    pub approximate_len: u64,
    /// Number of tables
    pub table_count: u64,
    /// Number of blob files
    pub blob_file_count: u64,
    /// If `true`, a background compaction is running
    pub running: bool,
}

/// Estimated share of a space, or one part of it, in its storage
#[derive(Clone, Debug, PartialEq, Eq, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerSpaceStats {
    /// Space, as `namespace/name`
    pub space: String,
    /// Part, like `chunks` or `blobs.manifests`, or `None` for a space of one part
    pub part: Option<String>,
    /// Name of the storage
    pub storage: String,
    /// Estimated row count of flushed data, including removed rows and old values until compaction
    pub approx_items: Option<u64>,
    /// Estimated size of flushed data in bytes
    pub approx_bytes: Option<u64>,
}

/// Response of `GET /stats`
#[derive(Clone, Debug, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerStats {
    /// Disk space of the database in bytes
    pub disk_space: u64,
    /// Write buffer size in bytes
    pub write_buffer_size: u64,
    /// Number of queued memtable flushes
    pub outstanding_flushes: u64,
    /// Number of running compactions
    pub active_compactions: u64,
    /// Number of journals
    pub journal_count: u64,
    /// Disk space of the journals in bytes
    pub journal_disk_space: u64,
    /// Block cache capacity in bytes
    pub cache_capacity: u64,
    /// Block cache size in bytes
    pub cache_size: u64,
    /// Every storage
    pub storages: Vec<OverseerStorageStats>,
    /// Every space and part
    pub spaces: Vec<OverseerSpaceStats>,
}
