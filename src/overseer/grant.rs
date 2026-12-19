//! Grants the app's middleware gives Overseer's requests.

use zerompk::ToMessagePack;

/// Access level of a grant, each including the ones before it
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub enum OverseerAccess {
    /// Rows, blob downloads and stats
    Read,
    /// Inserts, replaces and deletes too
    Write,
    /// Maintenance too: flush, compact and rotate
    Admin,
}

/// Holder of a grant
#[derive(Clone, Debug, PartialEq, Eq, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerPrincipal {
    /// Unique id
    pub id: String,
    /// Display name
    pub label: String,
}

/// Request extension that lets a request into Overseer
///
/// Every route but ticket downloads answers 401 without one.
#[derive(Clone, Debug, PartialEq, Eq, ToMessagePack, specta::Type)]
#[msgpack(map)]
pub struct OverseerGrant {
    /// Holder of the grant
    pub principal: OverseerPrincipal,
    /// Access level of the grant
    pub access: OverseerAccess,
}

impl OverseerGrant {
    /// Creates a grant of `access` to the principal `id`, shown as `label`.
    pub fn new(id: impl ToString, label: impl Into<String>, access: OverseerAccess) -> Self {
        Self {
            principal: OverseerPrincipal {
                id: id.to_string(),
                label: label.into(),
            },
            access,
        }
    }
}
