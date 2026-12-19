//! Test access to an [`Overseer`]'s spaces, edits and requests.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use zerompk::ToMessagePack;

use super::catalog::to_value;
use super::{Admitted, AuditAction, AuditEvent, Data, Overseer, OverseerInsertRequest, Principal};

/// A space as Overseer treats it once its policies are applied
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// Why it won't write the space, if it won't
    pub read_only: Option<String>,
    /// The space's own limit on values shown in a page
    pub max_value_bytes: Option<usize>,
    /// The space an alias points into, as `namespace/name`
    pub target: Option<String>,
    /// Whether the app names a blob's download
    pub blob_meta: bool,
    /// The derivation that rebuilds the space, if it's derived
    pub derived_by: Option<String>,
}

/// Every space Overseer shows, by `namespace/name`. Fails once the database has closed, as a request would.
pub fn shown(overseer: &Overseer) -> Result<BTreeMap<String, Shown>> {
    let live = admit(overseer)?;
    let name = |index: usize| {
        let id = &live.catalog.spaces[index].id;
        format!("{}/{}", id.namespace, id.name)
    };
    Ok(live
        .catalog
        .spaces
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let shown = Shown {
                read_only: entry.read_only().map(str::to_owned),
                max_value_bytes: entry.policy.max_value_bytes,
                target: live.targets[index].map(name),
                blob_meta: entry.policy.blob_meta.is_some(),
                derived_by: entry.derived_by.clone(),
            };
            (name(index), shown)
        })
        .collect())
}

/// The schema Overseer generated for the frontend
pub fn schema(overseer: &Overseer) -> &str {
    &overseer.schema
}

/// Inserts `value` under `key` into `space`, as `namespace/name`, the way Overseer's insert route does, or the code it
/// refuses with and why
pub fn insert(
    overseer: &Overseer,
    space: &str,
    key: &impl ToMessagePack,
    value: &impl ToMessagePack,
) -> Result<Result<(), String>> {
    let live = admit(overseer)?;
    let (namespace, name) = space.split_once('/').ok_or_else(|| anyhow!("`{space}` isn't `namespace/name`"))?;
    let index = live.find_space(namespace, name).map_err(|error| anyhow!("{}", error.message))?;
    let request = OverseerInsertRequest {
        key: Data(to_value(key)?),
        value: Data(to_value(value)?),
    };
    let principal = Principal {
        id: "testkit".to_owned(),
        label: "testkit".to_owned(),
    };
    let mut event = AuditEvent::new(principal, AuditAction::Insert, Some(space.to_owned()));
    Ok(live
        .insert(index, &request, &mut event)
        .map(drop)
        .map_err(|error| format!("{}: {}", error.code, error.message)))
}

/// A request Overseer has let in, which holds the database's handles until it's dropped
pub struct Request(#[expect(dead_code, reason = "only held, as a request in flight holds it")] Admitted);

/// Lets a request in and holds it there, as a slow one would be, or the code Overseer turns it away with
pub fn request(overseer: &Overseer) -> Result<Request, String> {
    overseer.admit().map(Request).map_err(|error| error.code.to_owned())
}

fn admit(overseer: &Overseer) -> Result<Admitted> {
    overseer.admit().map_err(|error| anyhow!("{}: {}", error.code, error.message))
}
