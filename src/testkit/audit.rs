//! The store audit: every record of `meta` against the trees as plain fjall reads them, for a store at rest, after an
//! open finished or a crash's next open. It knows the format on its own rather than going through `Meta` or `Layout`,
//! which are what it checks.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::store::{Entry, Raw};

/// What every store at rest holds as its format
const FORMAT: [u8; 4] = 1u32.to_be_bytes();

impl Raw {
    /// Every way the store's meta disagrees with its trees, or holds what no store at rest should, empty when it's sound
    pub fn audit(&self) -> Result<Vec<String>> {
        audit(self)
    }
}

/// See [`Raw::audit`]:
/// - `meta_format` is `1`
/// - every `space/` entry lives in `shared` or the tree its id names, which exists and has its settings recorded, and
///   no other entry has its id or its dedicated tree
/// - the parts of a composite space, `{space}.{part}`, are recorded as its type and derivation, as staging records them
/// - no tree is left that no entry names, and no settings are recorded for one
/// - every tree keeps large values apart in blob files exactly when its recorded settings say so, as fjall recorded
///   when it created the tree
/// - every row in `shared` is under the id of a space there
/// - `next_space_id` is past every id in use
/// - no migration is in progress, no sweep is owed and no pre-migration backup is recorded, since an open that
///   succeeded clears all three
/// - every rebuild owed is by a derivation a space names
/// - no record is one the format doesn't have
pub fn audit(raw: &Raw) -> Result<Vec<String>> {
    let meta = raw.meta()?;
    let mut problems = Vec::new();
    match &meta.format {
        Some(format) if *format == FORMAT => {}
        Some(format) => problems.push(format!("`meta_format` is {format:02x?}, not 1")),
        None => problems.push("`meta` has no `meta_format`".to_owned()),
    }

    let keyspaces: BTreeSet<String> = raw.keyspaces().into_iter().collect();
    let mut by_id: BTreeMap<u16, &str> = BTreeMap::new();
    let mut shared_ids = BTreeSet::new();
    for (name, entry) in &meta.spaces {
        if let Some(other) = by_id.insert(entry.id, name) {
            problems.push(format!("`{other}` and `{name}` both have the id {}", entry.id));
        }
        match entry.tree.as_str() {
            "shared" => {
                shared_ids.insert(entry.id);
            }
            tree if tree == format!("space#{}", entry.id) => {
                if !meta.trees.contains_key(tree) {
                    problems.push(format!("the tree `{tree}` of `{name}` has no recorded settings"));
                }
            }
            tree => problems.push(format!("`{name}` has the id {} but lives in `{tree}`, which isn't its tree", entry.id)),
        }
        if !keyspaces.contains(&entry.tree) {
            problems.push(format!("the tree `{}` of `{name}` doesn't exist", entry.tree));
        }
    }

    let mut first_parts: BTreeMap<&str, (&str, &Entry)> = BTreeMap::new();
    for (name, entry) in &meta.spaces {
        let space = space_of(name);
        let (first, recorded) = *first_parts.entry(space).or_insert((name, entry));
        if (&entry.hash, &entry.type_name, &entry.derived_by) != (&recorded.hash, &recorded.type_name, &recorded.derived_by) {
            problems.push(format!("`{first}` and `{name}` are parts of `{space}`, but are recorded as different types"));
        }
    }

    let named: BTreeSet<&str> = meta.spaces.values().map(|entry| entry.tree.as_str()).collect();
    for keyspace in &keyspaces {
        if keyspace != "meta" && keyspace != "shared" && !named.contains(keyspace.as_str()) {
            let rows = raw.rows(keyspace)?.len();
            problems.push(format!("the tree `{keyspace}` belongs to no space, and holds {rows} rows"));
        }
    }
    for (tree, settings) in &meta.trees {
        if tree != "shared" && !named.contains(tree.as_str()) {
            problems.push(format!("`meta` records settings for the tree `{tree}`, which no space lives in"));
        }
        if keyspaces.contains(tree) && raw.separates_values(tree)? != settings.has_blob() {
            let (does, recorded) = match settings.has_blob() {
                true => ("doesn't keep", "does"),
                false => ("keeps", "doesn't"),
            };
            problems.push(format!("the tree `{tree}` {does} large values apart, but its recorded settings say it {recorded}"));
        }
    }

    let mut strays: BTreeMap<Option<u16>, usize> = BTreeMap::new();
    for (key, _) in raw.rows("shared")? {
        let id = key.first_chunk::<2>().map(|id| u16::from_be_bytes(*id));
        if id.is_none_or(|id| !shared_ids.contains(&id)) {
            *strays.entry(id).or_default() += 1;
        }
    }
    for (id, rows) in strays {
        problems.push(match id {
            Some(id) => format!("`shared` holds {rows} rows under the id {id}, which no space there has"),
            None => format!("`shared` holds {rows} keys too short to have an id"),
        });
    }

    let reserved = meta.in_progress.iter().flat_map(|(_, ids)| ids.iter().map(|(id, _)| *id));
    if let Some(highest) = by_id.keys().copied().chain(reserved).max() {
        match meta.next_space_id {
            Some(next) if next > u32::from(highest) => {}
            Some(next) => problems.push(format!("`next_space_id` is {next}, but the id {highest} is in use")),
            None => problems.push(format!("there's no `next_space_id`, but the id {highest} is in use")),
        }
    }

    if let Some((identity, ids)) = &meta.in_progress {
        problems.push(format!("a migration is in progress, {identity:#x}, with the ids {ids:?}"));
    }
    if meta.sweep_owed {
        problems.push("`shared` is still owed a sweep".to_owned());
    }
    if let Some(archive) = &meta.pre_migration_backup {
        problems.push(format!("the pre-migration backup `{archive}` is still recorded"));
    }
    let derivations: BTreeSet<&str> = meta.spaces.values().filter_map(|entry| entry.derived_by.as_deref()).collect();
    for derivation in &meta.rebuilds {
        if !derivations.contains(derivation.as_str()) {
            problems.push(format!("a rebuild is owed by `{derivation}`, which no space names"));
        }
    }
    for key in &meta.unknown {
        problems.push(format!("`meta` has the record `{key}`, which isn't one of the format's"));
    }
    Ok(problems)
}

/// The space the entry `name` belongs to: `name` up to the first `.` after its group, since neither a space's name nor a
/// part's holds a `/`, and a space's name holds no `.`
fn space_of(name: &str) -> &str {
    let start = name.rfind('/').map_or(0, |slash| slash + 1);
    name[start..].find('.').map_or(name, |dot| &name[..start + dot])
}
