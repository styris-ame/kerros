//! Stats of every storage and space, and maintenance by storage.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem::DropGuard;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{MutexGuard, PoisonError, mpsc};

use anyhow::anyhow;
use axum::extract::{Extension, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use fjall::{KeyspaceCreateOptions, OptimisticTxKeyspace};

use crate::database::Work;
use crate::estimate::{SpaceEstimate, estimate_shared, memtable_size, tree_estimate};
use crate::meta::{META_KEYSPACE, Meta, SHARED_TREE};
use crate::overseer::audit::{Audit, notify};
use crate::overseer::{
    Access, Admitted, ApiError, AuditAction, AuditOutcome, Grant, Live, OverseerMaintenanceRequest, OverseerMaintenanceResponse,
    OverseerSpaceStats, OverseerStats, OverseerStorageKind, OverseerStorageStats, Provider, SpaceId, audited, call, decode,
};
use crate::space::RawSpace;

pub(crate) async fn stats(State(provider): State<Provider>, grant: Option<Extension<Grant>>) -> Response {
    call(provider, grant, Access::Read, Live::stats).await
}

pub(crate) async fn flush(State(provider): State<Provider>, grant: Option<Extension<Grant>>, request: Request) -> Response {
    maintenance(provider, grant, request, Task::Flush).await
}

pub(crate) async fn rotate(State(provider): State<Provider>, grant: Option<Extension<Grant>>, request: Request) -> Response {
    maintenance(provider, grant, request, Task::Rotate).await
}

/// Answers 202 once the compaction has started.
pub(crate) async fn compact(State(provider): State<Provider>, grant: Option<Extension<Grant>>, request: Request) -> Response {
    let mut response = maintenance(provider, grant, request, Task::Compact).await;
    if response.status() == StatusCode::OK {
        *response.status_mut() = StatusCode::ACCEPTED;
    }
    response
}

#[derive(Clone, Copy)]
enum Task {
    /// Rotates the memtable and waits until it's written out as a disk table
    Flush,
    /// Rotates the memtable without waiting
    Rotate,
    /// A major compaction, in the background
    Compact,
}

async fn maintenance(provider: Provider, grant: Option<Extension<Grant>>, request: Request, task: Task) -> Response {
    let action = match task {
        Task::Flush => AuditAction::Flush,
        Task::Rotate => AuditAction::Rotate,
        Task::Compact => AuditAction::Compact,
    };
    audited(provider, grant, action, None, request, move |admitted, body, audit| {
        let request: OverseerMaintenanceRequest = decode(body)?;
        audit.event.storage = Some(request.storage.clone());
        maintain(admitted, task, &request.storage, audit)
    })
    .await
}

/// Runs `task` on the storage `name`. Flushes and rotations write through the closing gate, so
/// none starts once the database has closed.
fn maintain(admitted: &Admitted, task: Task, name: &str, audit: &mut Audit) -> Result<OverseerMaintenanceResponse, ApiError> {
    // Checked first, since opening a keyspace that isn't there would create it. Keyspaces are only
    // deleted while a database opens, so it's still there when it's opened, and that one handle is
    // all the task uses.
    if !admitted.database.keyspace_exists(name) {
        return Err(ApiError::no_such_storage(name));
    }
    let keyspace = admitted.database.keyspace(name, KeyspaceCreateOptions::default)?;
    let background = match task {
        Task::Flush | Task::Rotate => {
            let done = admitted.gate.write(|| match task {
                Task::Flush => keyspace.inner().rotate_memtable_and_wait(),
                _ => keyspace.inner().rotate_memtable().map(drop),
            });
            done.map_err(|_| ApiError::unavailable())??;
            false
        }
        Task::Compact => {
            start_compaction(admitted, keyspace, name, audit)?;
            true
        }
    };
    Ok(OverseerMaintenanceResponse {
        storage: name.to_owned(),
        background,
    })
}

/// A compaction's own share of the handles and its gate entry, which keeps closing the database
/// waiting for it. Dropping it clears the storage's running flag, however the compaction ends.
type Compaction = DropGuard<(Admitted, String), fn((Admitted, String))>;

/// Starts a major compaction on its own thread, one per storage at a time, and audits it again
/// when it finishes, never before the request's own event.
fn start_compaction(admitted: &Admitted, keyspace: OptimisticTxKeyspace, name: &str, audit: &mut Audit) -> Result<(), ApiError> {
    let job = admitted.background(Work::OverseerCompaction)?;
    if !job.compacting().insert(name.to_owned()) {
        return Err(ApiError::busy(name));
    }
    let compaction = Compaction::new((job, name.to_owned()), |(job, name)| {
        job.compacting().remove(&name);
    });

    let mut finished = audit.event.clone();
    let callback = admitted.audit.clone();
    let (request_told, told) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("overseer-compaction".to_owned())
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| keyspace.inner().major_compact()));
            // The handle goes before the compaction's gate entry
            drop(keyspace);
            drop(compaction);

            finished.outcome = match result {
                Ok(Ok(())) => AuditOutcome::Done,
                Ok(Err(error)) => failed(&anyhow!(error)),
                Err(_) => failed(&anyhow!("The compaction panicked")),
            };
            // Ends once the request's event has gone out, when its sender drops
            let _ = told.recv();
            notify(callback.as_ref(), &finished);
        })
        .map_err(anyhow::Error::from)?;
    audit.event.outcome = AuditOutcome::Started;
    audit.after_notify(move || drop(request_told));
    Ok(())
}

fn failed(error: &anyhow::Error) -> AuditOutcome {
    log::error!("Overseer compaction failed: {error:#}");
    AuditOutcome::Failed {
        status: StatusCode::INTERNAL_SERVER_ERROR.as_u16(),
        code: "internal".to_owned(),
        message: format!("{error:#}"),
    }
}

/// Stats show search indexes and system storage by name and size only, never what's in them.
impl Live {
    fn compacting(&self) -> MutexGuard<'_, HashSet<String>> {
        self.compacting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stats(&self) -> Result<OverseerStats, ApiError> {
        let database = self.database.inner();
        let meta = Meta::load(&self.database)?;
        let mut names = self.database.list_keyspace_names();
        names.sort();

        let mut storages = Vec::with_capacity(names.len());
        for name in names {
            // Listed, so it exists, and the options are never used
            let keyspace = self.database.keyspace(&name, KeyspaceCreateOptions::default)?;
            let keyspace = keyspace.inner();
            storages.push(OverseerStorageStats {
                name: name.to_string(),
                kind: self.storage_kind(&name, &meta),
                disk_space: keyspace.disk_space(),
                memtable_size: memtable_size(keyspace),
                approximate_len: keyspace.approximate_len() as u64,
                table_count: keyspace.table_count() as u64,
                blob_file_count: keyspace.blob_file_count() as u64,
                running: self.compacting().contains(&*name),
            });
        }

        let shared = self.shared_estimates(&meta)?;
        let mut spaces: Vec<OverseerSpaceStats> = self
            .catalog
            .parts()
            .map(|(space, part)| {
                let estimate = part_estimate(part, shared.as_ref());
                OverseerSpaceStats {
                    space: space.to_string(),
                    part: part_label(space, part),
                    storage: part.tree().to_owned(),
                    approx_items: estimate.map(|estimate| estimate.items),
                    approx_bytes: estimate.map(|estimate| estimate.bytes),
                }
            })
            .collect();
        spaces.sort_by(|a, b| (&a.space, &a.part).cmp(&(&b.space, &b.part)));

        Ok(OverseerStats {
            disk_space: database.disk_space()?,
            write_buffer_size: database.write_buffer_size(),
            outstanding_flushes: database.outstanding_flushes() as u64,
            active_compactions: database.active_compactions() as u64,
            journal_count: database.journal_count() as u64,
            journal_disk_space: database.journal_disk_space()?,
            cache_capacity: database.cache_capacity(),
            cache_size: database.cache_size(),
            storages,
            spaces,
        })
    }

    /// What the storage `name` holds. A dedicated tree's space is the one Overseer shows with a part
    /// in it, since every space the store holds is declared.
    fn storage_kind(&self, name: &str, meta: &Meta) -> OverseerStorageKind {
        let mut spaces_in = self.catalog.parts().filter(|(_, part)| part.tree() == name).map(|(space, _)| space);
        if name == META_KEYSPACE {
            return OverseerStorageKind::System;
        }
        if name == SHARED_TREE {
            let spaces: BTreeSet<&SpaceId> = spaces_in.collect();
            return OverseerStorageKind::Shared {
                spaces: u32::try_from(spaces.len()).unwrap_or(u32::MAX),
            };
        }
        match (spaces_in.next().map(ToString::to_string), meta.settings(name)) {
            (Some(space), Some(settings)) => OverseerStorageKind::Dedicated {
                space,
                traits: settings.traits(),
            },
            _ => OverseerStorageKind::Foreign,
        }
    }

    /// Every space's estimated share of `shared` by id, from the ids `meta` has there. `None` when
    /// there's no estimate.
    fn shared_estimates(&self, meta: &Meta) -> Result<Option<HashMap<u16, SpaceEstimate>>, ApiError> {
        if !self.database.keyspace_exists(SHARED_TREE) {
            return Ok(Some(HashMap::new()));
        }
        let shared = self.database.keyspace(SHARED_TREE, KeyspaceCreateOptions::default)?;
        Ok(estimate_shared(&shared, &meta.ids_in(SHARED_TREE), None))
    }
}

/// A part's estimated figures: its share of `shared` from `shared`'s estimates, or a dedicated
/// tree's own, since the part is all it holds. [`RawSpace::estimate`] gives the same for one part
/// alone.
fn part_estimate(part: &RawSpace, shared: Option<&HashMap<u16, SpaceEstimate>>) -> Option<SpaceEstimate> {
    if part.tree() == SHARED_TREE {
        return shared.map(|estimates| estimates.get(&part.id()).copied().unwrap_or_default());
    }
    Some(tree_estimate(part.keyspace()))
}

/// What `part` is called in `space`: its full name past the namespace, and past the space's name
/// and a `.` where it starts with them. A space that's all one part has none.
fn part_label(space: &SpaceId, part: &RawSpace) -> Option<String> {
    let name = part.name().strip_prefix(&format!("{}/", space.namespace)).unwrap_or(part.name());
    if name == space.name {
        return None;
    }
    Some(name.strip_prefix(&format!("{}.", space.name)).unwrap_or(name).to_owned())
}

#[cfg(all(test, feature = "search"))]
mod tests {
    use anyhow::Result;
    use fjall::{PersistMode, Slice};

    use super::*;
    use crate::database::{StageSpace, open_test};
    use crate::overseer::Overseer;
    use crate::overseer::{OverseerDirection, OverseerScanRequest};
    use crate::prelude::*;
    use crate::{BlobOptions, DatabaseConfig, Dedicated, LargeBlobSpace, Placement, SearchSpace, StoreSpace};

    type Notes = StoreSpace<u32, Slice>;
    const MIB: u64 = 1024 * 1024;

    #[test]
    fn stats_show_each_storage_and_each_part_with_its_estimate() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_test(DatabaseConfig::new(dir.path()), |group| {
            let notes = Notes::stage(group, "notes", Placement::Shared)?;
            let logs = Notes::stage(group, "logs", Dedicated::new(MIB).fifo(8 * MIB).into())?;
            let blobs = Dedicated::new(MIB).blob(BlobOptions::default());
            let files = <LargeBlobSpace<u32> as StageSpace>::stage(group, "files", blobs)?;
            let search = SearchSpace::<u32>::stage(group, "search", ())?;
            Ok((notes, logs, files, search))
        })?;
        let (notes, logs, ..) = &*db;
        let mut tx = db.write_tx()?;
        for number in 0..300 {
            notes.insert(&mut tx, number, Slice::from(&b"note"[..]))?;
        }
        for number in 0..5 {
            logs.insert(&mut tx, number, Slice::from(&b"log"[..]))?;
        }
        tx.commit()??;
        db.persist(PersistMode::SyncAll)?;
        for name in db.fjall().list_keyspace_names() {
            db.fjall().keyspace(&name, KeyspaceCreateOptions::default)?.inner().rotate_memtable_and_wait()?;
        }

        let overseer = Overseer::builder(&db).build()?;
        let live = overseer.admit().map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let stats = live.stats().map_err(|error| anyhow::anyhow!("{error:?}"))?;

        let kinds: Vec<(&str, &OverseerStorageKind)> =
            stats.storages.iter().map(|storage| (storage.name.as_str(), &storage.kind)).collect();
        let dedicated = |space: &str, traits: &[&str]| OverseerStorageKind::Dedicated {
            space: space.to_owned(),
            traits: traits.iter().map(ToString::to_string).collect(),
        };
        assert_eq!(
            kinds,
            [
                ("meta", &OverseerStorageKind::System),
                (
                    "shared",
                    &OverseerStorageKind::Shared {
                        spaces: 3
                    }
                ),
                ("space#1", &dedicated("test/logs", &["FIFO 8.0 MiB"])),
                ("space#3", &dedicated("test/files", &["Blobs"])),
            ]
        );

        let spaces: Vec<(&str, Option<&str>, &str, Option<u64>)> = stats
            .spaces
            .iter()
            .map(|space| (space.space.as_str(), space.part.as_deref(), space.storage.as_str(), space.approx_items))
            .collect();
        assert_eq!(
            spaces,
            [
                ("test/files", Some("chunks"), "space#3", Some(0)),
                ("test/files", Some("manifests"), "shared", Some(0)),
                ("test/files", Some("staging"), "shared", Some(0)),
                ("test/logs", None, "space#1", Some(5)),
                ("test/notes", None, "shared", Some(300)),
                ("test/search", Some("documents"), "shared", Some(0)),
                ("test/search", Some("postings"), "shared", Some(0)),
            ]
        );
        let shared = stats.storages.iter().find(|storage| storage.name == SHARED_TREE).expect("shared is listed");
        let listed = |name: &str| stats.spaces.iter().find(|space| space.space == name).expect("the space is listed");
        assert_eq!(listed("test/notes").approx_bytes, Some(shared.disk_space), "notes are all of shared");
        for (space, name) in [(notes, "test/notes"), (logs, "test/logs")] {
            let estimate = space.estimate().map(|estimate| (estimate.items, estimate.bytes));
            let shown = listed(name);
            assert_eq!(estimate, shown.approx_items.zip(shown.approx_bytes), "a space's own estimate is what stats show");
        }

        let index = live.catalog.find("test", "notes").expect("notes are in the catalog");
        let request = OverseerScanRequest {
            cursor: None,
            dir: OverseerDirection::Forward,
            limit: 1,
            prefix: None,
            from: None,
            to: None,
        };
        let page = live.scan(index, &request).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!((page.approx_total, page.rows[0].key.0.as_ref()), (Some(300), &0u32.to_be_bytes()[..]));
        Ok(())
    }

    #[test]
    fn maintenance_only_reaches_storages_that_exist() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open_test(DatabaseConfig::new(dir.path()), |group| Notes::stage(group, "notes", Placement::Shared))?;
        let overseer = Overseer::builder(&db).build()?;
        let admitted = overseer.admit().map_err(|error| anyhow::anyhow!("{error:?}"))?;
        let principal = crate::overseer::Principal {
            id: "test".to_owned(),
            label: "test".to_owned(),
        };
        let mut audit = Audit::new(crate::overseer::AuditEvent::new(principal, AuditAction::Flush, None));
        for task in [Task::Flush, Task::Rotate, Task::Compact] {
            let refused = maintain(&admitted, task, "space#9", &mut audit).expect_err("there's no such storage");
            assert_eq!(refused.code, "no_such_storage");
        }
        assert!(!db.fjall().keyspace_exists("space#9"), "nothing was created by asking");
        let flushed = maintain(&admitted, Task::Flush, SHARED_TREE, &mut audit).map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!((flushed.storage.as_str(), flushed.background), (SHARED_TREE, false));
        Ok(())
    }
}
