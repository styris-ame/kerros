//! An HTTP API to browse and edit every space of a [`Database`].

use std::collections::HashSet;
use std::ops::Deref;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use anyhow::{Result, anyhow};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use fjall::OptimisticTxDatabase;
use zerompk::{FromMessagePack, ToMessagePack};

use crate::Database;
use crate::database::{Gate, GateEntry, Revocable, Work};

mod audit;
mod blob;
mod catalog;
pub(crate) mod check;
mod codec;
mod grant;
mod rows;
mod schema;
mod system;
#[cfg(feature = "testkit")]
pub mod testkit;
mod wire;

pub use audit::{AuditAction, AuditEvent, AuditOutcome, AuditRow};
pub use catalog::{
    BlobMeta, OverseerKey, OverseerSpace, OverseerStoreValue, OverseerValue, SliceStoreValue, SpacePolicy, TypedStoreValue,
};
pub(crate) use catalog::{Catalog, CatalogBuilder, Registration, SpaceId, sealed::SpaceHandle};
pub use grant::{OverseerAccess as Access, OverseerGrant as Grant, OverseerPrincipal as Principal};
pub use wire::*;

use audit::{Audit, AuditFn};
use catalog::SpaceEntry;

/// File name [`Overseer::export_schema`] writes
pub const SCHEMA_FILE: &str = "overseer_schema.ts";

/// Request limits
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverseerLimits {
    /// Maximum rows per page
    pub page_rows: u32,
    /// Maximum bytes per page, past which the page ends with a cursor
    pub page_bytes: usize,
    /// Maximum value size shown in a page, unless the space's policy sets its own
    pub max_value_bytes: usize,
    /// Maximum holders listed per held blob row
    pub max_holds: usize,
    /// Maximum value size `get` returns in full
    pub full_value_bytes: usize,
    /// Maximum request body size
    pub request_bytes: usize,
    /// Lifetime of a download ticket
    pub ticket_lifetime: Duration,
}

impl Default for OverseerLimits {
    fn default() -> Self {
        Self {
            page_rows: 500,
            page_bytes: 8 * 1024 * 1024,
            max_value_bytes: 256 * 1024,
            max_holds: 100,
            full_value_bytes: 32 * 1024 * 1024,
            request_bytes: 1024 * 1024,
            ticket_lifetime: Duration::from_secs(10 * 60),
        }
    }
}

/// HTTP API to browse and edit one [`Database`], served by [`router`]
///
/// Holds no handle to the database once it closes, and answers every request with 503 from then on.
pub struct Overseer {
    /// The generated schema without its hash line, which is what the hash covers
    schema: String,
    schema_hash: String,
    limits: OverseerLimits,
    gate: Arc<Gate>,
    audit: Option<AuditFn>,
    live: Arc<LiveSlot>,
}

/// The part of an [`Overseer`] that holds the database's handles.
pub(crate) struct Live {
    catalog: Arc<Catalog>,
    /// Each space's alias target, by index into the catalog
    targets: Vec<Option<usize>>,
    /// For each space, the held blob spaces whose holders are its keys, so a row's holds can be
    /// found before it's deleted
    holders: Vec<Vec<usize>>,
    database: OptimisticTxDatabase,
    /// Every write goes through it, so none can land once the database has closed
    gate: Arc<Gate>,
    audit: Option<AuditFn>,
    /// Storages with a compaction running, by name
    compacting: Mutex<HashSet<String>>,
    /// Keys the download tickets. It's new for every Overseer, so tickets die with it.
    secret: [u8; 32],
    limits: OverseerLimits,
}

/// The Overseer's own reference to its [`Live`] part, emptied when the database's gate closes.
struct LiveSlot(Mutex<Option<Arc<Live>>>);

impl LiveSlot {
    fn lock(&self) -> MutexGuard<'_, Option<Arc<Live>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Revocable for LiveSlot {
    fn revoke(&self) {
        let live = self.lock().take();
        drop(live);
    }
}

/// A request counted on the closing gate, with the handles it may use. `live` is declared before
/// the entry, so it drops first, and the gate never sees the request done while it still holds a
/// handle. The fields are private and reached through `Deref`, so a closure using it always
/// captures the whole of it, never only the handles.
pub(crate) struct Admitted {
    live: Arc<Live>,
    _entry: GateEntry,
}

impl Admitted {
    /// Lets go of the handles and keeps counting the request, for a download whose body outlives
    /// its blocking work.
    pub(crate) fn into_entry(self) -> GateEntry {
        let Self {
            live,
            _entry: entry,
        } = self;
        drop(live);
        entry
    }

    /// Counts background work this request starts as its own entry on the gate, with its own
    /// share of the handles, so it can outlive the request.
    pub(crate) fn background(&self, work: Work) -> Result<Self, ApiError> {
        Ok(Self {
            _entry: self.gate.enter(work).map_err(|_| ApiError::unavailable())?,
            live: self.live.clone(),
        })
    }
}

impl Deref for Admitted {
    type Target = Live;

    fn deref(&self) -> &Live {
        &self.live
    }
}

/// Builder for an [`Overseer`]
pub struct OverseerBuilder {
    catalog: Catalog,
    /// Policies set on spaces this database didn't open, which fail the build
    errors: Vec<String>,
    database: OptimisticTxDatabase,
    gate: Arc<Gate>,
    limits: OverseerLimits,
    audit: Option<AuditFn>,
}

impl Overseer {
    /// Creates a builder for an Overseer over `database`.
    pub fn builder<S>(database: &Database<S>) -> OverseerBuilder {
        OverseerBuilder {
            catalog: (**database.catalog()).clone(),
            errors: Vec::new(),
            database: database.fjall().clone(),
            gate: database.gate().clone(),
            limits: OverseerLimits::default(),
            audit: None,
        }
    }

    /// Returns the blake3 hash of the generated schema.
    pub fn schema_hash(&self) -> &str {
        &self.schema_hash
    }

    /// Writes the generated schema into `dir` as [`SCHEMA_FILE`], unless it is unchanged.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn export_schema(&self, dir: impl AsRef<Path>) -> Result<()> {
        let dir = dir.as_ref();
        let content = format!("export const schemaHash = \"{}\";\n\n{}", self.schema_hash, self.schema);
        let path = dir.join(SCHEMA_FILE);
        if std::fs::read(&path).is_ok_and(|existing| existing == content.as_bytes()) {
            return Ok(());
        }
        std::fs::create_dir_all(dir)?;
        std::fs::write(&path, content)?;
        Ok(())
    }

    /// Counts a request on the closing gate and hands it the handles, or answers 503 once the
    /// database is closing.
    fn admit(&self) -> Result<Admitted, ApiError> {
        let entry = self.gate.enter(Work::OverseerRequest).map_err(|_| ApiError::unavailable())?;
        let live = self.live.lock().clone().ok_or_else(ApiError::unavailable)?;
        Ok(Admitted {
            live,
            _entry: entry,
        })
    }
}

impl Live {
    fn space(&self, index: usize) -> &SpaceEntry {
        &self.catalog.spaces[index]
    }

    /// The space a route names. Search spaces have no rows to show, so no route reaches them.
    fn find_space(&self, namespace: &str, name: &str) -> Result<usize, ApiError> {
        self.catalog.find(namespace, name).ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "no_such_space", format!("There's no space '{namespace}/{name}'"))
        })
    }
}

impl OverseerBuilder {
    /// Sets the policy of `space`, which `policy` receives as it stands and returns changed.
    ///
    /// # Examples
    ///
    /// ```
    /// # use kerros::{AliasSpace, Database, DatabaseConfig, RkyvSpace, Schema, SpaceGroup};
    /// # use kerros::overseer::Overseer;
    /// #
    /// # #[derive(SpaceGroup)]
    /// # struct ContactSpaces {
    /// #     names: RkyvSpace<u32, String>,
    /// #     by_name: AliasSpace<String, u32>,
    /// # }
    /// #
    /// # #[derive(Schema)]
    /// # struct Spaces {
    /// #     contacts: ContactSpaces,
    /// # }
    /// #
    /// # let folder = tempfile::tempdir()?;
    /// # let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
    /// let overseer = Overseer::builder(&database)
    ///     .policy(&database.contacts.by_name, |policy| policy.targets(&database.contacts.names))
    ///     .build()?;
    /// #
    /// # Ok::<_, anyhow::Error>(())
    /// ```
    pub fn policy<S: OverseerSpace>(mut self, space: &S, policy: impl FnOnce(SpacePolicy<S>) -> SpacePolicy<S>) -> Self {
        let part = space.primary_part();
        match self.catalog.position(part) {
            Some(index) => {
                let entry = &mut self.catalog.spaces[index];
                let current = SpacePolicy {
                    policy: std::mem::take(&mut entry.policy),
                    _space: std::marker::PhantomData,
                };
                entry.policy = policy(current).policy;
            }
            None => self.errors.push(format!("'{}' wasn't opened through this database", part.name())),
        }
        self
    }

    /// Sets the request limits.
    pub fn limits(mut self, limits: OverseerLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Calls `audit` on a blocking thread after every authorized write or maintenance request, refused ones included,
    /// and after every background compaction.
    pub fn on_audit(mut self, audit: impl Fn(&AuditEvent) + Send + Sync + 'static) -> Self {
        self.audit = Some(Arc::new(audit));
        self
    }

    /// Builds the Overseer and generates its schema.
    ///
    /// # Errors
    ///
    /// Will return `Err` if a policy names a space of another database, if an alias's target is ambiguous or keyed by
    /// another type, or if a stored type can't be described, like two types sharing a name.
    pub fn build(self) -> Result<Overseer> {
        if !self.errors.is_empty() {
            return Err(anyhow!("Overseer policy: {}", self.errors.join("; ")));
        }
        let catalog = Arc::new(self.catalog);
        for entry in &catalog.spaces {
            entry.id.validate()?;
        }
        let targets = alias_targets(&catalog)?;
        let schema = schema::generate(&catalog, &targets)?;
        let schema_hash = blake3::hash(schema.as_bytes()).to_hex().to_string();
        let mut secret = [0; 32];
        getrandom::fill(&mut secret).map_err(|error| anyhow!("Overseer couldn't generate its ticket secret: {error}"))?;

        let holders = holder_spaces(&catalog);
        let live = Arc::new(LiveSlot(Mutex::new(Some(Arc::new(Live {
            catalog,
            targets,
            holders,
            database: self.database,
            gate: self.gate.clone(),
            audit: self.audit.clone(),
            compacting: Mutex::default(),
            secret,
            limits: self.limits,
        })))));
        let revocable: Weak<LiveSlot> = Arc::downgrade(&live);
        self.gate.revoke_on_close(revocable);
        Ok(Overseer {
            schema,
            schema_hash,
            limits: self.limits,
            gate: self.gate,
            audit: self.audit,
            live,
        })
    }
}

/// Finds the space each alias's values point into: the one the app named with `.targets()`, which
/// must be keyed by the alias's value type, or else the only space keyed by it. With several, the
/// app has to name one, and with none the alias has no target.
fn alias_targets(catalog: &Catalog) -> Result<Vec<Option<usize>>> {
    let spaces = &catalog.spaces;
    spaces
        .iter()
        .enumerate()
        .map(|(index, alias)| {
            let Some(value) = alias.space.types.value.filter(|_| alias.space.kind.is_alias()) else {
                return Ok(None);
            };
            if let Some(primary) = &alias.policy.target {
                let target = catalog
                    .position(primary)
                    .ok_or_else(|| anyhow!("Alias '{}' targets a space that wasn't opened through this database", alias.id))?;
                let key = spaces[target].space.types.key;
                if key.id != value.id {
                    return Err(anyhow!(
                        "Alias '{}' holds `{}` keys but targets '{}', which is keyed by `{}`",
                        alias.id,
                        value.name,
                        spaces[target].id,
                        key.name
                    ));
                }
                return Ok(Some(target));
            }

            let candidates: Vec<usize> =
                (0..spaces.len()).filter(|&other| other != index && spaces[other].space.types.key.id == value.id).collect();
            match candidates[..] {
                [] => Ok(None),
                [target] => Ok(Some(target)),
                _ => Err(anyhow!(
                    "Alias '{}' holds `{}` keys, which could point into any of {}. Name one with `.policy(&alias, |p| p.targets(&space))`",
                    alias.id,
                    value.name,
                    candidates.iter().map(|&other| format!("'{}'", spaces[other].id)).collect::<Vec<_>>().join(", ")
                )),
            }
        })
        .collect()
}

/// For each space, the held blob spaces whose holder type is its key type, so each of its rows is
/// a holder there.
fn holder_spaces(catalog: &Catalog) -> Vec<Vec<usize>> {
    let spaces = &catalog.spaces;
    spaces
        .iter()
        .map(|space| {
            let key = space.space.types.key.id;
            (0..spaces.len())
                .filter(|&held| spaces[held].space.types.holder.is_some_and(|holder| holder.id == key))
                .collect()
        })
        .collect()
}

/// Gives the router the current [`Overseer`], called at the start of every request.
type Provider = Arc<dyn Fn() -> Result<Arc<Overseer>> + Send + Sync>;

/// Creates Overseer's routes, which answer with the Overseer `provider` returns, or with 503 on an error.
///
/// Every request needs a [`Grant`] inserted by the app's middleware. The routes must stay out of any CORS layer that
/// allows credentials for other origins, sibling subdomains included.
pub fn router<P>(provider: P) -> Router
where
    P: Fn() -> Result<Arc<Overseer>> + Clone + Send + Sync + 'static,
{
    let provider: Provider = Arc::new(provider);
    Router::new()
        .route("/session", get(session))
        .route("/stats", get(system::stats))
        .route("/s/{namespace}/{name}/scan", post(rows::scan))
        .route("/s/{namespace}/{name}/get", post(rows::get))
        .route("/s/{namespace}/{name}/key", post(rows::key))
        .route("/s/{namespace}/{name}/insert", post(rows::insert))
        .route("/s/{namespace}/{name}/replace", post(rows::replace))
        .route("/s/{namespace}/{name}/delete", post(rows::delete))
        .route("/s/{namespace}/{name}/blob/ticket", post(blob::ticket))
        .route("/dl/{ticket}", get(blob::download))
        .route("/maintenance/flush", post(system::flush))
        .route("/maintenance/rotate", post(system::rotate))
        .route("/maintenance/compact", post(system::compact))
        .layer(axum::middleware::map_response(no_store))
        .with_state(provider)
}

async fn no_store(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// Any grant may ask who it is and which schema the server runs, while the database is open.
async fn session(State(provider): State<Provider>, grant: Option<Extension<Grant>>) -> Response {
    let session = current(&provider).and_then(|overseer| {
        let grant = authorize(grant, None)?;
        overseer.admit()?;
        Ok(OverseerSession {
            grant,
            schema_hash: overseer.schema_hash.clone(),
        })
    });
    respond(session)
}

fn respond(result: Result<impl ToMessagePack, ApiError>) -> Response {
    match result {
        Ok(response) => msgpack(&response),
        Err(error) => error.into_response(),
    }
}

/// An error answer, with its code from Overseer's fixed list, and the row it's about for the
/// conflicts that have one.
#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    current: Option<Box<OverseerRow>>,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            current: None,
        }
    }

    fn with_row(mut self, row: OverseerRow) -> Self {
        self.current = Some(Box::new(row));
        self
    }

    pub(crate) fn read_only_space(reason: &str) -> Self {
        Self::new(StatusCode::FORBIDDEN, "read_only_space", reason)
    }

    pub(crate) fn no_such_storage(name: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, "no_such_storage", format!("There's no storage '{name}'"))
    }

    pub(crate) fn exists(row: OverseerRow) -> Self {
        Self::new(StatusCode::CONFLICT, "exists", "There's already a row under that key").with_row(row)
    }

    /// The row changed since the client loaded it, which `row` shows as it is now.
    pub(crate) fn stale(row: OverseerRow) -> Self {
        Self::new(StatusCode::CONFLICT, "stale", "The row has changed since it was loaded").with_row(row)
    }

    pub(crate) fn not_replaceable(row: OverseerRow) -> Self {
        let message = "A row with an undecodable key can only be deleted";
        Self::new(StatusCode::CONFLICT, "not_replaceable", message).with_row(row)
    }

    pub(crate) fn tx_conflict() -> Self {
        Self::new(StatusCode::CONFLICT, "tx_conflict", "Another write touched the row at the same time")
    }

    /// The row is a holder in a held blob space, and deleting it would strand its holds.
    pub(crate) fn holds_blobs(held: &SpaceId) -> Self {
        let message = format!("This row still holds blobs in '{held}'. Release them through the app before deleting it");
        Self::new(StatusCode::CONFLICT, "holds_blobs", message)
    }

    pub(crate) fn busy(storage: &str) -> Self {
        Self::new(StatusCode::CONFLICT, "busy", format!("A compaction is already running on '{storage}'"))
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid", message)
    }

    /// A value or typed key that doesn't fit its type.
    pub(crate) fn decode(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "decode", message)
    }

    pub(crate) fn bad_cursor(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_cursor", message)
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    /// A ticket past its life, or for a blob that's been replaced or deleted since.
    pub(crate) fn ticket_expired() -> Self {
        Self::new(StatusCode::NOT_FOUND, "ticket_expired", "The download link has expired, or its blob has changed")
    }

    pub(crate) fn too_large(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", message)
    }

    fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "The database isn't available right now")
    }
}

/// A failed storage read or other server fault, which no code on the list covers. Its detail is
/// logged, not sent.
impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        log::error!("Overseer request failed: {error:#}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "The server couldn't complete the request")
    }
}

impl From<fjall::Error> for ApiError {
    fn from(error: fjall::Error) -> Self {
        anyhow::Error::from(error).into()
    }
}

impl From<tokio::task::JoinError> for ApiError {
    fn from(error: tokio::task::JoinError) -> Self {
        anyhow::Error::from(error).into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = msgpack(&OverseerError {
            code: self.code.to_owned(),
            message: self.message,
            current: self.current.map(|row| *row),
        });
        *response.status_mut() = self.status;
        response
    }
}

fn msgpack(value: &impl ToMessagePack) -> Response {
    match zerompk::to_msgpack_vec(value) {
        Ok(body) => ([(header::CONTENT_TYPE, HeaderValue::from_static("application/msgpack"))], body).into_response(),
        Err(error) => {
            log::error!("Overseer couldn't encode its response: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The app's current Overseer, or 503 when it has none. It holds no handles, so nothing needs
/// counting until the request is [admitted](Overseer::admit).
fn current(provider: &Provider) -> Result<Arc<Overseer>, ApiError> {
    provider().map_err(|error| {
        log::warn!("Overseer has no database: {error:#}");
        ApiError::unavailable()
    })
}

/// The request's grant, which must allow at least `access` when that's given.
fn authorize(grant: Option<Extension<Grant>>, access: Option<Access>) -> Result<Grant, ApiError> {
    let Some(Extension(grant)) = grant else {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthenticated", "The app didn't let this request into Overseer"));
    };
    if let Some(access) = access
        && grant.access < access
    {
        return Err(ApiError::forbidden(format!("This needs {access:?} access")));
    }
    Ok(grant)
}

/// Runs an operation that isn't on one space on a blocking thread. The admitted request goes with
/// the work, so its handles and its gate entry end with it.
async fn call<Res>(
    provider: Provider,
    grant: Option<Extension<Grant>>,
    access: Access,
    work: impl FnOnce(&Live) -> Result<Res, ApiError> + Send + 'static,
) -> Response
where
    Res: ToMessagePack + Send + 'static,
{
    let result = async {
        let overseer = current(&provider)?;
        authorize(grant, Some(access))?;
        let admitted = overseer.admit()?;
        blocking(move || work(&admitted)).await
    };
    respond(result.await)
}

/// Runs a space operation on a blocking thread: finds the space, and hands
/// `work` the msgpack body to [`decode`]. The body is read before the request is admitted, so a
/// slow client never holds up closing the database.
async fn space_call<Res>(
    provider: Provider,
    grant: Option<Extension<Grant>>,
    (namespace, name): (String, String),
    request: Request,
    access: Access,
    work: impl FnOnce(&Live, usize, &[u8]) -> Result<Res, ApiError> + Send + 'static,
) -> Response
where
    Res: ToMessagePack + Send + 'static,
{
    let result = async {
        let overseer = current(&provider)?;
        authorize(grant, Some(access))?;
        let body = read_body(request, overseer.limits.request_bytes).await?;
        let admitted = overseer.admit()?;
        blocking(move || {
            let live: &Live = &admitted;
            work(live, live.find_space(&namespace, &name)?, &body)
        })
        .await
    };
    respond(result.await)
}

/// A write or maintenance request, which once it has passed auth is audited whatever its outcome.
/// `work` notes what it learns on the event as it goes, and the event is handed to the app after
/// the work has let go of its handles.
async fn audited<Res>(
    provider: Provider,
    grant: Option<Extension<Grant>>,
    action: AuditAction,
    space: Option<String>,
    request: Request,
    work: impl FnOnce(&Admitted, &[u8], &mut Audit) -> Result<Res, ApiError> + Send + 'static,
) -> Response
where
    Res: ToMessagePack + Send + 'static,
{
    let access = match action {
        AuditAction::Insert | AuditAction::Replace | AuditAction::Delete => Access::Write,
        AuditAction::Flush | AuditAction::Rotate | AuditAction::Compact => Access::Admin,
    };
    let authorized = current(&provider).and_then(|overseer| Ok((authorize(grant, Some(access))?, overseer)));
    let (grant, overseer) = match authorized {
        Ok(authorized) => authorized,
        Err(error) => return error.into_response(),
    };

    let mut audit = Audit::new(AuditEvent::new(grant.principal, action, space));
    let admitted = async {
        let body = read_body(request, overseer.limits.request_bytes).await?;
        Ok((body, overseer.admit()?))
    }
    .await;
    let callback = overseer.audit.clone();
    let result = blocking(move || {
        // A panic still answers, and is audited, as a failure. Nothing can panic after a commit.
        let result = admitted.and_then(|(body, admitted)| {
            catch_unwind(AssertUnwindSafe(|| work(&admitted, &body, &mut audit)))
                .unwrap_or_else(|_| Err(anyhow!("The request panicked").into()))
        });
        if let Err(error) = &result {
            audit.event.outcome = AuditOutcome::Failed {
                status: error.status.as_u16(),
                code: error.code.to_owned(),
                message: error.message.clone(),
            };
        }
        audit.finish(callback.as_ref());
        result
    })
    .await;
    respond(result)
}

/// A write to one row of the space the route names.
async fn space_write<Res>(
    provider: Provider,
    grant: Option<Extension<Grant>>,
    (namespace, name): (String, String),
    request: Request,
    action: AuditAction,
    work: impl FnOnce(&Live, usize, &[u8], &mut AuditEvent) -> Result<Res, ApiError> + Send + 'static,
) -> Response
where
    Res: ToMessagePack + Send + 'static,
{
    let space = format!("{namespace}/{name}");
    audited(provider, grant, action, Some(space), request, move |live, body, audit| {
        work(live, live.find_space(&namespace, &name)?, body, &mut audit.event)
    })
    .await
}

/// A request body as the route's request type, which may borrow from it.
fn decode<'a, T: FromMessagePack<'a>>(body: &'a [u8]) -> Result<T, ApiError> {
    zerompk::from_msgpack(body).map_err(|error| ApiError::invalid(format!("The request body doesn't fit this route: {error}")))
}

/// The body of a POST, which must be msgpack, as that's what makes a cross-origin page need a
/// preflight to send it.
async fn read_body(request: Request, limit: usize) -> Result<Bytes, ApiError> {
    let content_type = request.headers().get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).unwrap_or("");
    let mime = content_type.split(';').next().unwrap_or("").trim();
    if !mime.eq_ignore_ascii_case("application/msgpack") {
        return Err(ApiError::invalid("Send the request body as application/msgpack"));
    }
    axum::body::to_bytes(request.into_body(), limit).await.map_err(|error| {
        let over_limit = std::iter::successors(Some(&error as &dyn std::error::Error), |error| error.source())
            .any(|error| error.is::<http_body_util::LengthLimitError>());
        if over_limit {
            ApiError::too_large(format!("The request body is over {limit} bytes"))
        } else {
            ApiError::invalid("The request body couldn't be read")
        }
    })
}

/// Runs storage work on a blocking thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, ApiError> + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work).await?
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use fjall::Slice;

    use super::*;
    use crate::database::{StageSpace, open_test};
    use crate::prelude::*;
    use crate::{AliasSpace, DatabaseConfig, NoTx, Placement, StoreSpace};

    type Notes = StoreSpace<u32, Slice>;

    fn open<T>(dir: &Path, stage: impl Fn(&mut crate::database::SpaceGroup) -> Result<T>) -> Result<Database<T>> {
        open_test(DatabaseConfig::new(dir), stage)
    }

    fn live(overseer: &Overseer) -> Result<Admitted> {
        overseer.admit().map_err(|error| anyhow!("{}", error.message))
    }

    /// Why Overseer won't write `test/{name}`, if it won't
    fn read_only(overseer: &Overseer, name: &str) -> Result<Option<String>> {
        let live = live(overseer)?;
        let index = live.catalog.find("test", name).expect("the space is in the catalog");
        Ok(live.space(index).read_only().map(str::to_owned))
    }

    /// Inserts the row `number` into `test/{name}` through Overseer, or says why it's refused
    fn insert(overseer: &Overseer, name: &str, number: u32) -> Result<Result<(), &'static str>> {
        let live = live(overseer)?;
        let index = live.catalog.find("test", name).expect("the space is in the catalog");
        let request = OverseerInsertRequest {
            key: Data(catalog::to_value(&number)?),
            value: Data(catalog::to_value(&Bytes::from_static(b"row"))?),
        };
        let principal = Principal {
            id: "test".to_owned(),
            label: "test".to_owned(),
        };
        let mut event = AuditEvent::new(principal, AuditAction::Insert, None);
        Ok(live.insert(index, &request, &mut event).map(drop).map_err(|error| error.code))
    }

    #[test]
    fn a_derived_space_is_only_written_through_overseer_when_its_policy_says_so() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open(dir.path(), |group| {
            let index = group.stage::<Notes, _>("index", Placement::Shared, Some("IndexV1"))?;
            let nightly = group.stage::<Notes, _>("nightly", Placement::Shared, Some("IndexV1"))?;
            let edited = group.stage::<Notes, _>("edited", Placement::Shared, Some("IndexV1"))?;
            Ok((index, nightly, edited, Notes::stage(group, "notes", Placement::Shared)?))
        })?;
        let overseer = Overseer::builder(&db)
            .policy(&db.0, |policy| policy.max_value_bytes(64))
            .policy(&db.1, |policy| policy.read_only("rebuilt every night"))
            .policy(&db.2, SpacePolicy::writable)
            .build()?;
        assert_eq!(read_only(&overseer, "index")?.as_deref(), Some("rebuilt by IndexV1"), "another policy keeps it");
        assert_eq!(read_only(&overseer, "nightly")?.as_deref(), Some("rebuilt every night"));
        assert_eq!(read_only(&overseer, "edited")?, None);
        assert_eq!(read_only(&overseer, "notes")?, None);
        // The schema names the derivation whatever the policy says
        let derived_by = overseer.schema.matches(r#""derivedBy": "IndexV1""#).count();
        assert_eq!((derived_by, overseer.schema.matches(r#""derivedBy": null"#).count()), (3, 1), "{}", overseer.schema);

        for refused in ["index", "nightly"] {
            assert_eq!(insert(&overseer, refused, 1)?, Err("read_only_space"), "{refused}");
        }
        assert_eq!(insert(&overseer, "edited", 1)?, Ok(()));
        assert_eq!(insert(&overseer, "notes", 1)?, Ok(()));
        assert_eq!((db.0.len(&NoTx)?, db.1.len(&NoTx)?, db.2.len(&NoTx)?), (0, 0, 1));
        Ok(())
    }

    #[test]
    fn a_policy_only_takes_a_space_of_the_database_the_builder_started_from() -> Result<()> {
        let (dir, other_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let notes = |dir: &Path| open(dir, |group| Notes::stage(group, "notes", Placement::Shared));
        let (db, other) = (notes(dir.path())?, notes(other_dir.path())?);
        // Both live at id 0 in `shared`, so only the open that staged them tells them apart
        let built = Overseer::builder(&db).policy(&*other, |policy| policy.max_value_bytes(10)).build();
        let error = built.err().expect("the build fails");
        assert_eq!(error.to_string(), "Overseer policy: 'test/notes' wasn't opened through this database");

        let overseer = Overseer::builder(&db).policy(&*db, |policy| policy.max_value_bytes(10)).build()?;
        assert_eq!(live(&overseer)?.space(0).policy.max_value_bytes, Some(10));
        Ok(())
    }

    #[test]
    fn an_alias_points_into_the_space_its_policy_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = open(dir.path(), |group| {
            let (first, second) =
                (Notes::stage(group, "first", Placement::Shared)?, Notes::stage(group, "second", Placement::Shared)?);
            Ok((first, second, AliasSpace::<String, u32>::stage(group, "names", Placement::Shared)?))
        })?;
        let ambiguous = Overseer::builder(&db).build().err().expect("the target is ambiguous").to_string();
        assert!(ambiguous.contains("could point into any of 'test/first', 'test/second'"), "{ambiguous}");

        let overseer = Overseer::builder(&db).policy(&db.2, |policy| policy.targets(&db.1)).build()?;
        let live = live(&overseer)?;
        let index = |name: &str| live.catalog.find("test", name);
        assert_eq!(live.targets[index("names").expect("the alias is in the catalog")], index("second"));
        Ok(())
    }
}
