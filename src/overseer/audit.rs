//! Audit events of Overseer's writes and maintenance.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use fjall::Slice;

use crate::overseer::Principal;

/// Called with every [`AuditEvent`], from a blocking thread, after the change has committed.
pub(crate) type AuditFn = Arc<dyn Fn(&AuditEvent) + Send + Sync>;

/// A request's event as its work fills it in, and what has to wait until the app has been told.
pub(crate) struct Audit {
    pub(crate) event: AuditEvent,
    after: Option<Box<dyn FnOnce() + Send>>,
}

impl Audit {
    pub(crate) fn new(event: AuditEvent) -> Self {
        Self {
            event,
            after: None,
        }
    }

    /// Runs `after` once the request's own event has gone to the app, or when the request fails
    /// to get that far.
    pub(crate) fn after_notify(&mut self, after: impl FnOnce() + Send + 'static) {
        self.after = Some(Box::new(after));
    }

    /// Hands the event to the app, then runs what was waiting on it.
    pub(crate) fn finish(self, audit: Option<&AuditFn>) {
        notify(audit, &self.event);
        if let Some(after) = self.after {
            after();
        }
    }
}

/// Hands `event` to the app. A panic in its callback is only logged, since the change it reports
/// has already committed and the request must still say so.
pub(crate) fn notify(audit: Option<&AuditFn>, event: &AuditEvent) {
    let Some(audit) = audit else {
        return;
    };
    if catch_unwind(AssertUnwindSafe(|| audit(event))).is_err() {
        log::error!("Overseer's audit callback panicked on a {:?} event", event.action);
    }
}

/// Audited request kind
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditAction {
    /// Row insert
    Insert,
    /// Row replace
    Replace,
    /// Row delete
    Delete,
    /// Journal flush
    Flush,
    /// Memtable rotation
    Rotate,
    /// Major compaction
    Compact,
}

/// Outcome of an audited request
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuditOutcome {
    /// The row was written, or the maintenance done
    Done,
    /// A compaction started in the background, and is audited again when it finishes
    Started,
    /// The request was refused or failed, and wrote nothing
    Failed {
        /// HTTP status of the answer
        status: u16,
        /// Error code of the answer, `internal` for a failed compaction
        code: String,
        /// Error message of the answer
        message: String,
    },
}

/// Row as stored before or after a write
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRow {
    /// Etag of the row, the blob id for a blob
    pub etag: [u8; 16],
    /// Stored value, the manifest for a blob
    pub stored: Slice,
}

/// Audited request
///
/// After a done write, any cached copy of the row under `space` and `key` is stale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEvent {
    /// Requesting principal
    pub principal: Principal,
    /// Request kind
    pub action: AuditAction,
    /// Space of a row request, as `namespace/name`
    pub space: Option<String>,
    /// Storage of a maintenance request
    pub storage: Option<String>,
    /// Key of the row without the space's id, once known
    pub key: Option<Vec<u8>>,
    /// Row before a done replace or delete
    pub before: Option<AuditRow>,
    /// Row after a done insert or replace
    pub after: Option<AuditRow>,
    /// Outcome of the request
    pub outcome: AuditOutcome,
}

impl AuditEvent {
    pub(crate) fn new(principal: Principal, action: AuditAction, space: Option<String>) -> Self {
        Self {
            principal,
            action,
            space,
            storage: None,
            key: None,
            before: None,
            after: None,
            outcome: AuditOutcome::Done,
        }
    }
}
