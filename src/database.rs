//! The database, its config and its backups.

use std::collections::HashSet;
use std::fmt;
use std::io::{Read, Write};
use std::mem::DropGuard;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use arc_swap::ArcSwap;
use fjall::{KeyspaceCreateOptions, OptimisticTxDatabase, OptimisticTxKeyspace, OptimisticWriteTx, PersistMode, Snapshot};

use tempfile::TempPath;

use crate::batch::{BACKUP_BATCH_BYTES, BatchWriter};
use crate::layout::{Layout, Listed, Startup};
use crate::meta::{META_KEYSPACE, pending_rebuilds, rebuild_key, recorded_trees};
use crate::placement::Placement;
use crate::schema::Schema;
use crate::space::RawSpace;
use crate::space_type::Declared;
use crate::{FjallResult, NoTx, Readable};

/// The shared keyspace's memtable size unless the config sets another
const SHARED_MEMTABLE_SIZE: u64 = 16 * 1024 * 1024;

/// File extension of every backup archive
pub const BACKUP_SUFFIX: &str = ".tar.zst";

const ZSTD_LEVEL: i32 = 6;
const ZSTD_WINDOW_LOG: u32 = 25;

const STEP_LIMIT: usize = 50;

/// How many names an archive may try, its own and the numbered ones after it, before landing it gives up
const MAX_ARCHIVE_NAMES: u32 = 1000;

/// Returns `true` if `name` is a backup archive's file name.
pub fn is_backup_archive(name: &str) -> bool {
    name.ends_with(BACKUP_SUFFIX)
}

/// Backup settings that can change while the database runs
///
/// Clones share their values. Backups only run when [`Database::create_backup`] is called.
#[derive(Clone)]
pub struct BackupSettings {
    inner: Arc<BackupSettingsInner>,
}

struct BackupSettingsInner {
    enabled: ArcSwap<bool>,
    path: ArcSwap<PathBuf>,
    max_backups: ArcSwap<u32>,
    max_size: ArcSwap<u64>,
}

impl BackupSettings {
    /// Creates enabled settings that keep up to `max_backups` archives of at most `max_size` bytes in all in `path`.
    pub fn new(path: PathBuf, max_backups: u32, max_size: u64) -> Self {
        Self {
            inner: Arc::new(BackupSettingsInner {
                enabled: ArcSwap::from_pointee(true),
                path: ArcSwap::from_pointee(path),
                max_backups: ArcSwap::from_pointee(max_backups),
                max_size: ArcSwap::from_pointee(max_size),
            }),
        }
    }

    /// Creates disabled settings with no path.
    pub fn disabled() -> Self {
        let settings = Self::new(PathBuf::new(), 0, 0);
        settings.set_enabled(false);
        settings
    }

    /// Returns `true` if backups are enabled.
    pub fn enabled(&self) -> bool {
        **self.inner.enabled.load()
    }
    /// Enables or disables backups.
    pub fn set_enabled(&self, enabled: bool) {
        self.inner.enabled.store(Arc::new(enabled));
    }

    /// Returns the folder backups are written to.
    pub fn path(&self) -> Arc<PathBuf> {
        self.inner.path.load_full()
    }
    /// Sets the folder backups are written to.
    pub fn set_path(&self, path: PathBuf) {
        self.inner.path.store(Arc::new(path));
    }

    /// Returns the number of scheduled backups kept.
    pub fn max_backups(&self) -> u32 {
        **self.inner.max_backups.load()
    }
    /// Sets the number of scheduled backups kept.
    pub fn set_max_backups(&self, max_backups: u32) {
        self.inner.max_backups.store(Arc::new(max_backups));
    }

    /// Returns the maximum total size of all backups in bytes, or 0 for no limit.
    ///
    /// Older backups are deleted until the total fits, even below `max_backups`. The latest backup is never deleted.
    pub fn max_size(&self) -> u64 {
        **self.inner.max_size.load()
    }
    /// Sets the maximum total size of all backups in bytes, or 0 for no limit.
    pub fn set_max_size(&self, max_size: u64) {
        self.inner.max_size.store(Arc::new(max_size));
    }

    /// Returns `true` if backups are enabled, kept and have a path.
    pub fn should_run(&self) -> bool {
        self.enabled() && self.max_backups() > 0 && !self.path().as_os_str().is_empty()
    }
}

/// Progress of a running backup, readable from any thread
pub struct BackupProgress {
    step: ArcSwap<String>,
    stage: AtomicU8,
    export_done: AtomicU64,
    export_total: AtomicU64,
    compress_done: AtomicU64,
    compress_total: AtomicU64,
    copy_done: AtomicU64,
    copy_total: AtomicU64,
    cancelled: AtomicBool,
}

const STAGE_RUNNING: u8 = 0;
const STAGE_COMPRESSED: u8 = 1;
const STAGE_LANDING: u8 = 2;
const STAGE_FINISHED: u8 = 3;

impl Default for BackupProgress {
    fn default() -> Self {
        Self {
            step: ArcSwap::from_pointee(String::from("Copying database")),
            stage: AtomicU8::new(STAGE_RUNNING),
            export_done: AtomicU64::new(0),
            export_total: AtomicU64::new(0),
            compress_done: AtomicU64::new(0),
            compress_total: AtomicU64::new(0),
            copy_done: AtomicU64::new(0),
            copy_total: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
        }
    }
}

impl BackupProgress {
    /// Returns the current step as a line of at most 42 characters.
    pub fn step(&self) -> Arc<String> {
        self.step.load_full()
    }

    fn set_step(&self, step: String) {
        self.step.store(Arc::new(step));
    }

    /// Returns the overall completion in `0.0..=1.0`.
    pub fn fraction(&self) -> f64 {
        fn phase(done: u64, total: u64) -> f64 {
            if total == 0 {
                0.0
            } else {
                (done as f64 / total as f64).min(1.0)
            }
        }
        match self.stage.load(Ordering::Relaxed) {
            STAGE_FINISHED => return 1.0,
            STAGE_LANDING => {
                let copy_total = self.copy_total.load(Ordering::Relaxed);
                return if copy_total > 0 {
                    0.95 + 0.05 * phase(self.copy_done.load(Ordering::Relaxed), copy_total)
                } else {
                    0.95
                };
            }
            STAGE_COMPRESSED => return 0.93,
            _ => {}
        }
        let compress_total = self.compress_total.load(Ordering::Relaxed);
        if compress_total > 0 {
            0.5 + 0.43 * phase(self.compress_done.load(Ordering::Relaxed), compress_total)
        } else {
            0.5 * phase(self.export_done.load(Ordering::Relaxed), self.export_total.load(Ordering::Relaxed))
        }
    }

    fn begin_export(&self, estimated_total: u64) {
        self.export_total.store(estimated_total.max(1), Ordering::Relaxed);
    }

    fn record_export(&self, bytes: u64) {
        self.export_done.fetch_add(bytes, Ordering::Relaxed);
    }

    fn begin_compression(&self, total: u64) {
        self.compress_total.store(total.max(1), Ordering::Relaxed);
    }

    fn begin_copy(&self, total: u64) {
        self.copy_done.store(0, Ordering::Relaxed);
        self.copy_total.store(total.max(1), Ordering::Relaxed);
    }

    fn record_copy(&self, done: u64) {
        self.copy_done.store(done, Ordering::Relaxed);
    }

    fn set_stage(&self, stage: u8) {
        self.stage.store(stage, Ordering::Relaxed);
    }

    /// Cancels the backup at its next step.
    pub fn request_cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if the backup was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn ensure_not_cancelled(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(anyhow!("backup cancelled"));
        }
        Ok(())
    }
}

struct CountingReader<'a, R> {
    inner: R,
    progress: &'a BackupProgress,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.progress.is_cancelled() {
            return Err(std::io::Error::other("backup cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.progress.compress_done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Database configuration
pub struct DatabaseConfig {
    /// Base folder of the database
    pub path: PathBuf,
    /// If `true`, the database is deleted on drop
    pub temporary: bool,
    /// Block cache capacity in bytes
    pub cache_size: u64,
    /// Memtable size of the shared keyspace in bytes
    pub shared_memtable_size: u64,
    /// Backup settings
    pub backup: BackupSettings,
    /// If `true`, an open backs the store up before running pending migrations
    pub back_up_before_migrations: bool,
}

impl DatabaseConfig {
    /// Creates a config for the database at `path`, with an 8 MiB cache and backups disabled.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            temporary: false,
            cache_size: 8 * 1024 * 1024,
            shared_memtable_size: SHARED_MEMTABLE_SIZE,
            backup: BackupSettings::disabled(),
            back_up_before_migrations: false,
        }
    }

    /// Sets an open to back the store up into the backup path before running pending migrations, as
    /// `pre-migration-{n}.tar.zst`. Defaults to `false`.
    ///
    /// An open with this set refuses to run pending migrations while no backup path is set.
    pub fn back_up_before_migrations(mut self, flag: bool) -> Self {
        self.back_up_before_migrations = flag;
        self
    }

    /// Sets the memtable size of the shared keyspace in bytes. Defaults to 16 MiB.
    ///
    /// The size is fixed when the keyspace is created. A later change only logs a warning.
    pub fn shared_memtable_size(mut self, bytes: u64) -> Self {
        self.shared_memtable_size = bytes;
        self
    }

    /// Sets the database to be deleted on drop.
    pub fn temporary(mut self, flag: bool) -> Self {
        self.temporary = flag;
        self
    }

    /// Sets the backup settings, sharing their values with `settings`.
    pub fn backup(mut self, settings: &BackupSettings) -> Self {
        self.backup = settings.clone();
        self
    }

    /// Sets the block cache capacity in bytes. Defaults to 8 MiB.
    pub fn cache_size(mut self, bytes: u64) -> Self {
        self.cache_size = bytes;
        self
    }

    pub(crate) fn open_at(&self, path: &Path, temporary: bool) -> fjall::Result<OptimisticTxDatabase> {
        OptimisticTxDatabase::builder(path)
            .temporary(temporary)
            .cache_size(self.cache_size)
            .max_journaling_size(64 * 1024 * 1024)
            .open()
    }
}

/// A kind of work that holds a database's handles while it runs, counted by the database's
/// closing gate so [`Database::close`] can wait for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    /// A [`LargeBlobWriter`](crate::LargeBlobWriter), or the [`StagedBlob`](crate::StagedBlob) it finalized into,
    /// or a [`StagedBlob`](crate::StagedBlob) from a finished [`PartialBlob`](crate::PartialBlob). An unfinished
    /// partial blob keeps nothing open, so it isn't counted.
    BlobUpload,
    /// An Overseer request, which for a download lasts as long as its response body.
    #[cfg(feature = "overseer")]
    OverseerRequest,
    /// A major compaction Overseer runs in the background.
    #[cfg(feature = "overseer")]
    OverseerCompaction,
}

/// Work still holding a closed database's handles when [`Database::close`] timed out
///
/// None of it can write to the database.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StillOpen {
    /// Blob writers and staged blobs still held
    pub blob_uploads: usize,
    /// Overseer requests, which stop at their next step
    pub overseer_requests: usize,
    /// Overseer's background compactions, which `close` always waits out, so a returned
    /// `StillOpen` never has any.
    compactions: usize,
}

impl StillOpen {
    fn count_mut(&mut self, work: Work) -> &mut usize {
        match work {
            Work::BlobUpload => &mut self.blob_uploads,
            #[cfg(feature = "overseer")]
            Work::OverseerRequest => &mut self.overseer_requests,
            #[cfg(feature = "overseer")]
            Work::OverseerCompaction => &mut self.compactions,
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl fmt::Display for StillOpen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "database closed with {} blob uploads and {} Overseer requests still holding its handles",
            self.blob_uploads, self.overseer_requests
        )
    }
}

impl std::error::Error for StillOpen {}

/// One per database, shared by everything that can write to it outside a caller's
/// transaction. Once closed, that work stops touching the database, and [`Gate::close`] waits
/// for it to let go of its handles.
#[derive(Default)]
pub(crate) struct Gate {
    closed: AtomicBool,
    /// Held shared by every [`Gate::write`], so `close` can wait out writes that saw the gate open.
    writing: RwLock<()>,
    live: Mutex<StillOpen>,
    released: Condvar,
    /// What lets go of its handles the moment the gate closes, like an Overseer's
    #[cfg(feature = "overseer")]
    revocable: Mutex<Vec<std::sync::Weak<dyn Revocable>>>,
}

/// Something holding a database's handles outside any counted work, which drops them when the
/// database's gate closes.
#[cfg(feature = "overseer")]
pub(crate) trait Revocable: Send + Sync {
    fn revoke(&self);
}

/// Counts one piece of [`Work`] as live on its gate until dropped.
pub(crate) type GateEntry = DropGuard<(Arc<Gate>, Work), fn((Arc<Gate>, Work))>;

/// Marks its gate closed when dropped, without waiting.
type ClosingGuard = DropGuard<Arc<Gate>, fn(Arc<Gate>)>;

impl Gate {
    fn closing_guard() -> ClosingGuard {
        ClosingGuard::new(Arc::default(), |gate| gate.mark_closed())
    }

    pub(crate) fn ensure_open(&self) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(anyhow!("The database is closed"));
        }
        Ok(())
    }

    /// Runs `write` unless the gate is closed. Every disk write made outside a caller's
    /// transaction goes through here, so once [`close`](Self::close) has marked the gate
    /// closed and waited out the writes already running, nothing touches the disk.
    pub(crate) fn write<R>(&self, write: impl FnOnce() -> R) -> Result<R> {
        let _writing = self.writing.read().unwrap_or_else(PoisonError::into_inner);
        self.ensure_open()?;
        Ok(write())
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        #[cfg(feature = "overseer")]
        {
            let revocable = std::mem::take(&mut *self.revocable.lock().unwrap_or_else(PoisonError::into_inner));
            for revocable in revocable.iter().filter_map(std::sync::Weak::upgrade) {
                revocable.revoke();
            }
        }
    }

    /// Has `revocable` let go of its handles when the gate closes, or right away if it already has.
    #[cfg(feature = "overseer")]
    pub(crate) fn revoke_on_close(&self, revocable: std::sync::Weak<dyn Revocable>) {
        let mut registered = self.revocable.lock().unwrap_or_else(PoisonError::into_inner);
        // Checked under the lock, so a close either finds this one or this sees the close
        if self.ensure_open().is_ok() {
            registered.retain(|other| other.strong_count() > 0);
            registered.push(revocable);
            return;
        }
        drop(registered);
        if let Some(revocable) = revocable.upgrade() {
            revocable.revoke();
        }
    }

    // The counts are only ever changed in single steps under the lock, so a poisoned lock
    // still holds valid counts.
    fn lock_live(&self) -> MutexGuard<'_, StillOpen> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts `work` as live until the returned entry drops. Fails once the gate is closed.
    pub(crate) fn enter(self: &Arc<Self>, work: Work) -> Result<GateEntry> {
        let mut live = self.lock_live();
        // Checked under the lock, so `close` either sees this entry or this sees the gate closed.
        self.ensure_open()?;
        *live.count_mut(work) += 1;
        Ok(GateEntry::new((self.clone(), work), |(gate, work)| gate.leave(work)))
    }

    fn leave(&self, work: Work) {
        let mut live = self.lock_live();
        *live.count_mut(work) -= 1;
        // Waiters wait on different conditions, so each recheck its own
        self.released.notify_all();
    }

    fn close(&self, timeout: Duration) -> Result<(), StillOpen> {
        self.mark_closed();
        drop(self.writing.write().unwrap_or_else(PoisonError::into_inner));
        let (live, _) = self
            .released
            .wait_timeout_while(self.lock_live(), timeout, |live| !live.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        // A compaction can't be stopped and keeps rewriting tables, so it's waited out past the
        // timeout. Everything else left by then can no longer write.
        let live = self.released.wait_while(live, |live| live.compactions > 0).unwrap_or_else(PoisonError::into_inner);
        if live.is_empty() {
            Ok(())
        } else {
            Err(*live)
        }
    }
}

/// The build phase of a database, which the schema stages every space through, a
/// [`group`](Self::group) at a time, once the pending migrations have run. Staging only works
/// out where each space lives: no space can be read or written until the database has
/// opened. Once every space is staged, the store is checked against what was declared, and
/// only then are the spaces recorded. Only [`Database::open`] makes and finishes one, so
/// finishing always runs.
#[doc(hidden)]
pub struct DatabaseInitializer {
    database: OptimisticTxDatabase,
    layout: Layout,
    /// The full names of the spaces staged so far
    staged: HashSet<String>,
    /// What spaces do once every tree is in place, before the database is handed out
    when_open: Vec<Box<dyn FnOnce() -> Result<()>>>,
    config: DatabaseConfig,
    gate: ClosingGuard,
    #[cfg(feature = "overseer")]
    catalog: crate::overseer::CatalogBuilder,
}

impl DatabaseInitializer {
    fn open(config: DatabaseConfig) -> Result<Self> {
        let database = config.open_at(&config.path, config.temporary)?;
        Ok(Self {
            layout: Layout::open(&database, &config.path, config.shared_memtable_size)?,
            database,
            staged: HashSet::new(),
            when_open: Vec::new(),
            config,
            gate: Gate::closing_guard(),
            #[cfg(feature = "overseer")]
            catalog: crate::overseer::CatalogBuilder::default(),
        })
    }

    /// Writes what staging worked out (see [`Layout::apply`]), runs what the spaces do once they're open, then cleans
    /// up what moves left behind (see [`Layout::finish`])
    fn finish<S>(self, spaces: S) -> Result<Database<S>> {
        let DatabaseInitializer {
            database,
            mut layout,
            when_open,
            config,
            gate,
            #[cfg(feature = "overseer")]
            catalog,
            ..
        } = self;
        layout.apply()?;
        for work in when_open {
            work()?;
        }
        layout.finish()?;

        Ok(Database {
            shared: Arc::new(Shared {
                spaces,
                handle: Handle {
                    database,
                },
                meta: layout.meta_keyspace().clone(),
                config,
                gate,
                #[cfg(feature = "overseer")]
                catalog: Arc::new(catalog.finish()),
            }),
        })
    }

    /// Stages every space with `stage`, and checks the store against them, which writes nothing
    fn stage<S>(&mut self, stage: &impl Fn(&mut Self) -> Result<S>) -> Result<S> {
        let spaces = stage(self)?;
        self.layout.check()?;
        Ok(spaces)
    }

    /// Stages every space with `stage` into a copy of the layout, which is thrown away, so a mistake in how one is
    /// declared, like a held blob variant's name, refuses the open before the backup and the migrations instead of
    /// after them, as does a move the `pending` migrations leave as it is and that couldn't be made. The real staging,
    /// which needs the store as the migrations leave it, comes once they've run.
    fn check_staging<S>(&self, stage: &impl Fn(&mut Self) -> Result<S>, pending: &[crate::MigrationDecl]) -> Result<()> {
        let mut dry = Self {
            database: self.database.clone(),
            layout: self.layout.dry(),
            staged: HashSet::new(),
            when_open: Vec::new(),
            config: DatabaseConfig::new(&self.config.path),
            gate: Gate::closing_guard(),
            #[cfg(feature = "overseer")]
            catalog: crate::overseer::CatalogBuilder::default(),
        };
        stage(&mut dry)?;
        dry.layout.check_moves_untouched_by(pending)
    }

    /// Backs the store up into the backup directory before its pending migrations run, staged beside the archives so
    /// landing it is a rename, when the config asks for it. What a crash left staged there, a copy of the whole store,
    /// is cleared first, whether or not this open backs up, since an open with nothing pending would otherwise leave it
    /// there for good.
    fn back_up_before_migrations(&mut self, startup: &Startup) -> Result<()> {
        let directory = self.config.backup.path();
        if directory.as_os_str().is_empty() {
            return Ok(());
        }
        let staging = directory.join(PRE_MIGRATION_STAGING);
        remove_dir(&staging)?;
        if !self.config.back_up_before_migrations {
            return Ok(());
        }
        let (database, config) = (&self.database, &self.config);
        self.layout.back_up(startup, &directory, |name| {
            let (export, archive) = (staging.join("export"), staging.join("archive"));
            std::fs::create_dir_all(&export)?;
            std::fs::create_dir_all(&archive)?;
            let landed = run_backup(database, config, &export, &archive, &BackupProgress::default(), Backup::PreMigration(name));
            if let Err(error) = remove_dir(&staging) {
                log::warn!("Clearing `{}` after the pre-migration backup failed: {error}", staging.display());
            }
            landed
        })
    }

    /// The group of spaces whose names `namespace` comes before, as `{namespace}/{name}`
    pub fn group(&mut self, namespace: &str) -> SpaceGroup<'_> {
        SpaceGroup {
            initializer: self,
            namespace: namespace.to_owned(),
            derived_by: None,
        }
    }
}

/// How the testkit stages spaces it has no schema for
#[cfg(feature = "testkit")]
impl DatabaseInitializer {
    /// Stages the space or part `full_name`, `declared` as a type, where `placement` puts it, as staging a space of that
    /// type does
    pub(crate) fn place(&mut self, full_name: &str, placement: Placement, declared: &Declared) -> Result<RawSpace> {
        self.layout.place(full_name, placement, declared)
    }

    /// Stages every space and part the store records, as it records it
    pub(crate) fn stage_recorded(&mut self) -> Result<std::collections::BTreeMap<String, RawSpace>> {
        let recorded = self.layout.recorded()?;
        recorded
            .into_iter()
            .map(|(name, placement, declared)| Ok((name.clone(), self.place(&name, placement, &declared)?)))
            .collect()
    }
}

/// The spaces of one namespace, which the schema stages a space group's fields through
#[doc(hidden)]
pub struct SpaceGroup<'a> {
    initializer: &'a mut DatabaseInitializer,
    namespace: String,
    /// The derivation that rebuilds the space being staged, if it's derived
    derived_by: Option<&'static str>,
}

impl SpaceGroup<'_> {
    pub(crate) fn database(&self) -> &OptimisticTxDatabase {
        &self.initializer.database
    }

    pub(crate) fn gate(&self) -> &Arc<Gate> {
        &self.initializer.gate
    }

    /// Stages the space `name` of type `S` with `options`, as a derived space when `derived_by` names the derivation
    /// that rebuilds it. It writes nothing, and the space can be read and written once the database has opened.
    pub fn stage<S: StageSpace<M>, M>(&mut self, name: &str, options: S::Options, derived_by: Option<&'static str>) -> Result<S> {
        self.derived_by = derived_by;
        let staged = S::stage(self, name, options);
        self.derived_by = None;
        staged
    }

    /// Claims the space `name` for one staging, which gives its full name. Every space stages through here, so a
    /// name is taken once. It can't be empty or hold a `/` or a `.`, since those separate a namespace from its spaces
    /// and a space from its parts.
    pub(crate) fn claim(&mut self, name: &str) -> Result<String> {
        if name.is_empty() || name.contains(['/', '.']) {
            bail!("`{name}` in `{}` isn't a space name, which can't be empty or hold a '/' or a '.'", self.namespace);
        }
        let full_name = format!("{}/{name}", self.namespace);
        if !self.initializer.staged.insert(full_name.clone()) {
            bail!("`{full_name}` is staged twice, but every space needs a name of its own in its namespace");
        }
        Ok(full_name)
    }

    /// The rows of the space or part `full_name`, `declared` as a type, where `placement` puts them once the database
    /// opens. A composite space's parts are named `{space}.{part}`, each declared as the space's own type and
    /// derivation. See [`Layout::place`].
    pub(crate) fn open_space(&mut self, full_name: &str, placement: Placement, declared: &Declared) -> Result<RawSpace> {
        let declared = Declared {
            derived_by: self.derived_by.map(str::to_owned),
            ..declared.clone()
        };
        self.initializer.layout.place(full_name, placement, &declared)
    }

    /// Runs `work` once every space's tree is in place, before the database is handed out, and fails the open with it.
    /// Staging writes nothing, so it's how a space cleans up what it left behind, like a blob space's interrupted
    /// uploads.
    pub(crate) fn when_open(&mut self, work: impl FnOnce() -> Result<()> + 'static) {
        self.initializer.when_open.push(Box::new(work));
    }

    /// Adds the space `name` of this group to Overseer's catalog, failing on an id that's taken or
    /// that Overseer's routes couldn't address. A derived space is read-only there unless a policy says otherwise.
    #[cfg(feature = "overseer")]
    pub(crate) fn register(&mut self, name: &str, registration: crate::overseer::Registration) -> Result<()> {
        let id = crate::overseer::SpaceId::new(&self.namespace, name)?;
        self.initializer.catalog.register(id, registration, self.derived_by)
    }

    /// Lists a search space's parts in Overseer's stats, owned by `name` in this group.
    #[cfg(feature = "overseer")]
    pub(crate) fn register_hidden(&mut self, name: &str, parts: &[&RawSpace]) -> Result<()> {
        let owner = crate::overseer::SpaceId::new(&self.namespace, name)?;
        let parts = parts.iter().map(|part| (*part).clone()).collect();
        self.initializer.catalog.register_hidden(owner, parts)
    }
}

/// Opens a space of any kind, composite ones included, as `name` in a group. `#[derive(SpaceGroup)]` stages each field
/// through it.
///
/// `Options` is [`Placement`] for a space of rows, `()` for a search space, whose parts always share, the chunks'
/// [`Dedicated`](crate::Dedicated) keyspace for a [`LargeBlobSpace`](crate::LargeBlobSpace), and
/// [`HeldBlobOptions`](crate::HeldBlobOptions) for a held one. `M` is always inferred: only store spaces use it, to tell
/// Overseer whether their values are a type of their own or plain `Slice`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a field of a space group",
    label = "not a space, or one whose types don't meet its bounds",
    note = "a field is an `RkyvSpace`, `Slot`, `Flag`, `StoreSpace`, `AliasSpace`, `SearchSpace`, `LargeBlobSpace` or `HeldBlobSpace`"
)]
pub trait StageSpace<M = ()>: Sized {
    type Options;

    /// Where `options` place the space, for a migration building it: `None` for a space no migration builds
    fn placement(options: &Self::Options) -> Option<Placement> {
        let _ = options;
        None
    }

    /// Declares the space as `name` in `group`. It writes nothing, and the space can be read and written once the
    /// database has opened.
    fn stage(group: &mut SpaceGroup, name: &str, options: Self::Options) -> Result<Self>;
}

/// Where `options` place a space of type `S`, with `M` inferred as staging infers it
#[doc(hidden)]
pub fn placement<S: StageSpace<M>, M>(options: S::Options) -> Option<Placement> {
    S::placement(&options)
}

/// An open database, which derefs to its schema `S`
///
/// Clones share the database. It closes once the last clone drops, or with [`close`](Self::close).
#[must_use]
pub struct Database<S> {
    shared: Arc<Shared<S>>,
}

struct Shared<S> {
    spaces: S,
    handle: Handle,
    meta: OptimisticTxKeyspace,
    config: DatabaseConfig,
    gate: ClosingGuard,
    #[cfg(feature = "overseer")]
    catalog: Arc<crate::overseer::Catalog>,
}

impl<S> Clone for Database<S> {
    fn clone(&self) -> Self {
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<S> Deref for Database<S> {
    type Target = S;

    fn deref(&self) -> &S {
        &self.shared.spaces
    }
}

impl<S: Schema> Database<S> {
    /// Opens the database at the config's path, creating it if it does not exist.
    ///
    /// Every check runs before anything is written. Pending migrations then run, after a backup when
    /// [`DatabaseConfig::back_up_before_migrations()`] is set. A failed migration leaves the database at the one before,
    /// and the next open runs it again.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if another process has the database open, if the schema is invalid or
    /// disagrees with the database, if a migration is pending with a backup asked for and no backup path, if the disk
    /// lacks room for a migration or a placement change, or if a migration fails.
    pub fn open(config: DatabaseConfig) -> Result<Self> {
        Self::open_with(config, || Ok(()))
    }

    /// Opens the database like [`open`](Self::open), calling `on_validated` after every check and before any write.
    ///
    /// # Errors
    ///
    /// Will return `Err` as [`open`](Self::open) does, or if `on_validated` does.
    pub fn open_with(config: DatabaseConfig, on_validated: impl FnOnce() -> Result<()>) -> Result<Self> {
        Self::open_listed(config, &Listed::of::<S>(), S::stage, on_validated)
    }
}

impl<S> Database<S> {
    /// Opens the store with `stage` staging its spaces and no migrations, as [`open_with`](Self::open_with) does with
    /// the schema's
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn open_staged(
        config: DatabaseConfig,
        stage: impl Fn(&mut DatabaseInitializer) -> Result<S>,
        on_validated: impl FnOnce() -> Result<()>,
    ) -> Result<Self> {
        Self::open_listed(config, &Listed::NONE, stage, on_validated)
    }

    /// Opens the store whose history `history` lists, with `stage` staging its spaces. Every check that only reads comes
    /// first: where the store is in the history, the spaces it holds there, what each pending migration describes, and
    /// that there's somewhere to back the store up to when the config asks for it. With nothing pending, staging and its
    /// check read only too, so they come first as well. Only once every check and `on_validated` have passed is
    /// anything written: a fresh store is created, a migration that didn't commit is thrown away, the store is backed
    /// up when migrations are pending and the config asks for it, they run, every space is staged against the schema
    /// if it isn't yet, and `finish` cleans up what moves and migrations left.
    pub(crate) fn open_listed(
        config: DatabaseConfig,
        history: &Listed,
        stage: impl Fn(&mut DatabaseInitializer) -> Result<S>,
        on_validated: impl FnOnce() -> Result<()>,
    ) -> Result<Self> {
        let mut initializer = DatabaseInitializer::open(config)?;
        let startup = initializer.layout.validate(history)?;
        startup.check_backup(initializer.config.back_up_before_migrations, &initializer.config.backup.path())?;
        // The spaces once staged, or the staging still to do once the migrations have run
        let staged = match startup.stages_first() {
            true => Ok(initializer.stage(&stage)?),
            false => {
                initializer.check_staging(&stage, startup.pending_of(history))?;
                Err(stage)
            }
        };
        on_validated()?;
        initializer.layout.create(history, &startup)?;
        initializer.layout.clean_up_migration()?;
        initializer.back_up_before_migrations(&startup)?;
        initializer.layout.run_pending(history, &startup)?;
        let spaces = match staged {
            Ok(spaces) => spaces,
            Err(stage) => initializer.stage(&stage)?,
        };
        initializer.finish(spaces)
    }

    /// Every space this database opened, as Overseer shows it.
    #[cfg(feature = "overseer")]
    pub(crate) fn catalog(&self) -> &Arc<crate::overseer::Catalog> {
        &self.shared.catalog
    }

    #[cfg(feature = "overseer")]
    pub(crate) fn gate(&self) -> &Arc<Gate> {
        &self.shared.gate
    }

    /// The fjall database under the store, which only the crate reaches
    pub(crate) fn fjall(&self) -> &OptimisticTxDatabase {
        &self.shared.handle.database
    }

    /// Returns a [`Handle`] to the database's transactions.
    pub fn handle(&self) -> Handle {
        self.shared.handle.clone()
    }

    /// Starts a new writeable transaction.
    ///
    /// # Errors
    ///
    /// Will return `Err` if creation failed.
    pub fn write_tx(&self) -> FjallResult<OptimisticWriteTx> {
        self.shared.handle.write_tx()
    }

    /// Starts a new read-only transaction (a.k.a. [`Snapshot`]).
    pub fn read_tx(&self) -> Snapshot {
        self.shared.handle.read_tx()
    }

    /// Flushes the active journal. The durability depends on the [`PersistMode`] used.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn persist(&self, mode: PersistMode) -> FjallResult<()> {
        self.shared.handle.persist(mode)
    }

    /// Returns the config the database was opened with.
    pub fn config(&self) -> &DatabaseConfig {
        &self.shared.config
    }

    /// Returns the backup settings.
    pub fn backup_settings(&self) -> &BackupSettings {
        &self.shared.config.backup
    }

    /// Returns the derivations whose spaces were created or emptied, and must be rebuilt.
    ///
    /// Each stays listed until [`clear_pending_rebuild`](Self::clear_pending_rebuild) clears it.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn pending_rebuilds(&self) -> FjallResult<Vec<String>> {
        pending_rebuilds(&NoTx, self.fjall(), &self.shared.meta)
    }

    /// Clears the pending rebuild of `derivation` in `tx`, which should be the transaction that starts the rebuild.
    pub fn clear_pending_rebuild(&self, tx: &mut OptimisticWriteTx, derivation: &str) {
        tx.remove(&self.shared.meta, rebuild_key(derivation));
    }

    /// Backs up a snapshot of the database into the backup path, and returns the archive's file name.
    ///
    /// Runs on the calling thread, staging the export in `staging_dir` and the archive in `archive_dir`.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if no backup path is set, if a volume lacks space, or if `progress` is
    /// cancelled.
    pub fn create_backup(&self, staging_dir: &Path, archive_dir: &Path, progress: &BackupProgress) -> Result<String> {
        let landed = run_backup(self.fjall(), &self.shared.config, staging_dir, archive_dir, progress, Backup::Scheduled)?;
        // So the UI sees 100% for a bit
        std::thread::sleep(Duration::from_millis(750));
        Ok(landed)
    }

    /// Closes the database, waiting up to `timeout` for blob uploads and Overseer requests to release it.
    ///
    /// From then on, blob writes and Overseer's writes fail without writing, and the next open cleans up what they
    /// left. Overseer's background compactions can't be stopped, and are waited for even past `timeout`.
    ///
    /// # Errors
    ///
    /// Will return `Err` with the work still holding the database once `timeout` passes.
    pub fn close(&self, timeout: Duration) -> Result<(), StillOpen> {
        self.shared.gate.close(timeout)
    }
}

/// Handle to a [`Database`]'s transactions, without its schema type
#[derive(Clone)]
pub struct Handle {
    database: OptimisticTxDatabase,
}

impl Handle {
    /// Starts a new writeable transaction.
    ///
    /// # Errors
    ///
    /// Will return `Err` if creation failed.
    pub fn write_tx(&self) -> FjallResult<OptimisticWriteTx> {
        self.database.write_tx()
    }

    /// Starts a new read-only transaction (a.k.a. [`Snapshot`]).
    pub fn read_tx(&self) -> Snapshot {
        self.database.read_tx()
    }

    /// Flushes the active journal. The durability depends on the [`PersistMode`] used.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn persist(&self, mode: PersistMode) -> FjallResult<()> {
        self.database.persist(mode)
    }
}

/// Opens the store at `config` with `stage` staging its spaces in the group `test`
#[cfg(test)]
pub(crate) fn open_test<T>(config: DatabaseConfig, stage: impl Fn(&mut SpaceGroup) -> Result<T>) -> Result<Database<T>> {
    Database::open_staged(config, |init| stage(&mut init.group("test")), || Ok(()))
}

fn copying_step(keyspace: &str) -> String {
    const PREFIX: &str = "Copying ";
    const SUFFIX: &str = " data";
    const ELLIPSIS: &str = "...";
    let budget = STEP_LIMIT - PREFIX.len() - SUFFIX.len();
    if keyspace.chars().count() <= budget {
        return format!("{PREFIX}{keyspace}{SUFFIX}");
    }
    let end = keyspace.char_indices().nth(budget - ELLIPSIS.len()).map_or(keyspace.len(), |(i, _)| i);
    format!("{PREFIX}{}{ELLIPSIS}{SUFFIX}", &keyspace[..end])
}

/// Which backups an archive is one of, which names it and decides the archives its retention counts
#[derive(Clone, Copy)]
enum Backup<'a> {
    /// One the app takes, named by when it's taken, which may delete older ones of its kind to make room
    Scheduled,
    /// The one an open takes before migrations run, under this name, which deletes no other kind's
    PreMigration(&'a str),
}

impl Backup<'_> {
    fn name(self) -> String {
        match self {
            Self::Scheduled => {
                let timestamp = jiff::ZonedDateTime::now().strftime("%Y-%m-%d_%H-%M-%S");
                format!("backup_{timestamp}{BACKUP_SUFFIX}")
            }
            Self::PreMigration(name) => name.to_owned(),
        }
    }

    fn retention(self, settings: &BackupSettings) -> Retention {
        match self {
            Self::Scheduled => Retention::scheduled(settings),
            Self::PreMigration(_) => Retention {
                of: is_pre_migration_archive,
                max_backups: PRE_MIGRATION_BACKUPS,
                max_size: 0,
            },
        }
    }
}

/// The archives a retention counts, and how many of them it keeps and up to what size in all
struct Retention {
    of: fn(&str) -> bool,
    max_backups: u32,
    max_size: u64,
}

impl Retention {
    /// The retention the backup settings give every archive but the pre-migration ones, which keep their own
    fn scheduled(settings: &BackupSettings) -> Self {
        Self {
            of: is_scheduled_archive,
            max_backups: settings.max_backups(),
            max_size: settings.max_size(),
        }
    }
}

/// How many pre-migration archives are kept, newest by when they landed
const PRE_MIGRATION_BACKUPS: u32 = 3;

/// Where a pre-migration backup is staged in the backup directory
const PRE_MIGRATION_STAGING: &str = "pre-migration.staging";

/// Returns `true` if `name` is an archive an open took before running migrations.
pub fn is_pre_migration_archive(name: &str) -> bool {
    name.starts_with("pre-migration-") && is_backup_archive(name)
}

fn is_scheduled_archive(name: &str) -> bool {
    is_backup_archive(name) && !is_pre_migration_archive(name)
}

/// Removes `dir` with everything in it, if it's there
fn remove_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn run_backup(
    database: &OptimisticTxDatabase,
    config: &DatabaseConfig,
    staging_dir: &Path,
    archive_dir: &Path,
    progress: &BackupProgress,
    backup: Backup,
) -> Result<String> {
    progress.set_step("Copying database".to_owned());
    let source_dir = config.path.as_path();
    let settings = &config.backup;
    let path = settings.path();
    if path.as_os_str().is_empty() {
        return Err(anyhow!("no backup directory configured"));
    }
    std::fs::create_dir_all(path.as_ref())?;

    for entry in std::fs::read_dir(path.as_ref())?.flatten() {
        if entry.path().extension().is_some_and(|e| e == "incoming") {
            let _ = std::fs::remove_file(entry.path());
        }
    }

    let source_size = directory_size(source_dir);
    if matches!(backup, Backup::Scheduled) && check_free_space(source_size, source_dir, path.as_ref(), staging_dir).is_err() {
        reclaim_backups_for_space(source_size, source_dir, path.as_ref(), staging_dir)?;
    }
    check_free_space(source_size, source_dir, path.as_ref(), staging_dir)?;

    progress.begin_export(source_size);

    {
        let backup_db = config.open_at(staging_dir, false)?;
        let snapshot = database.read_tx();
        database.persist(PersistMode::SyncAll)?;

        // Each tree is created with the settings it was, so a restored store keeps its kv separation and FIFO
        let settings = recorded_trees(&snapshot, database)?;
        let mut writer = BatchWriter::new(&backup_db, BACKUP_BATCH_BYTES);
        for name in database.list_keyspace_names() {
            if *name != *META_KEYSPACE {
                progress.set_step(copying_step(&name));
            }
            let source = database.keyspace(&name, KeyspaceCreateOptions::default)?;
            let target = match settings.get(&*name) {
                Some(settings) => backup_db.keyspace(&name, || settings.create_options())?,
                None => backup_db.keyspace(&name, KeyspaceCreateOptions::default)?,
            };
            for guard in snapshot.iter(database, &source) {
                progress.ensure_not_cancelled()?;
                let (key, value) = guard.into_inner()?;
                progress.record_export((key.len() + value.len()) as u64);
                writer.insert(&target, key, value);
                writer.checkpoint()?;
            }
        }
        writer.commit()?;
        backup_db.persist(PersistMode::SyncAll)?;
        drop(snapshot);

        progress.set_step("Compacting staged database".to_owned());
        for name in backup_db.list_keyspace_names() {
            progress.ensure_not_cancelled()?;
            let keyspace = backup_db.keyspace(&name, KeyspaceCreateOptions::default)?;
            keyspace.inner().rotate_memtable_and_wait()?;
            keyspace.inner().major_compact()?;
        }
    }

    if matches!(backup, Backup::PreMigration(_)) {
        crate::crash::reached(crate::crash::CrashPoint::BackingUp)?;
    }
    progress.set_step("Packing backup".to_owned());
    pack_and_land(staging_dir, archive_dir, path.as_ref(), &backup.name(), &backup.retention(settings), progress)
}

/// Packs `source` into an archive staged in `archive_dir`, lands it in `target_dir` (see [`persist_unique`] for its
/// name), and only then trims the older backups `retention` counts. Returns the name it landed under. The staged
/// archive is deleted whatever happens.
fn pack_and_land(
    source: &Path,
    archive_dir: &Path,
    target_dir: &Path,
    name: &str,
    retention: &Retention,
    progress: &BackupProgress,
) -> Result<String> {
    let staged = TempPath::try_from_path(archive_dir.join(name))?;
    progress.begin_compression(directory_size(source));
    compress_directory(source, &staged, progress)?;
    progress.set_stage(STAGE_COMPRESSED);

    progress.ensure_not_cancelled()?;
    progress.set_stage(STAGE_LANDING);
    let landed = land_archive(staged, target_dir, name, progress)?;

    progress.set_step("Cleaning up old backups".to_owned());
    if let Err(e) = enforce_retention(target_dir, &landed, retention) {
        log::warn!("Backup {landed} was saved, but cleaning up old backups failed: {e:#}");
    }

    progress.set_stage(STAGE_FINISHED);
    Ok(landed)
}

/// Moves the staged archive into `target_dir`, or copies it there when that's another volume. A copy is written
/// under a temporary `.incoming` name, which listing, retention and restore all skip, so a failed copy never leaves a
/// partial file that looks like a backup.
fn land_archive(staged: TempPath, target_dir: &Path, name: &str, progress: &BackupProgress) -> Result<String> {
    let landed = match persist_unique(staged, target_dir, name) {
        Ok(landed) => landed,
        Err(e) => {
            progress.set_step("Copying backup to destination".to_owned());
            let mut incoming = tempfile::Builder::new().suffix(".incoming").tempfile_in(target_dir)?;
            copy_file_cancellable(&e.path, incoming.as_file_mut(), progress)?;
            incoming.as_file().sync_all()?;
            persist_unique(incoming.into_temp_path(), target_dir, name).map_err(|e| e.error)?
        }
    };
    // The archive was synced, but its name in the directory wasn't, so a crash could still lose it
    sync_dir(target_dir)?;
    Ok(landed)
}

/// Makes the entries of `dir` durable, so a file just moved into it survives a crash. Windows keeps those in its
/// filesystem's journal, and can't open a directory to sync it.
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    if cfg!(unix) {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// Moves `file` into `dir` as `name`, or with `-2`, `-3`, … before the first `.` of `name` while that's taken
/// (`backup_x-2.prerestore.tar.zst`). It never replaces a file, and hands `file` back on any other failure, or once
/// [`MAX_ARCHIVE_NAMES`] are all taken, so a filesystem that always reports the name as taken can't loop forever.
fn persist_unique(mut file: TempPath, dir: &Path, name: &str) -> Result<String, tempfile::PathPersistError> {
    let (stem, extensions) = name.split_at(name.find('.').unwrap_or(name.len()));
    let mut candidate = name.to_owned();
    for n in 2..=MAX_ARCHIVE_NAMES {
        match file.persist_noclobber(dir.join(&candidate)) {
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => file = e.path,
            landed => return landed.map(|()| candidate),
        }
        candidate = format!("{stem}-{n}{extensions}");
    }
    file.persist_noclobber(dir.join(&candidate)).map(|()| candidate)
}

/// Cross-volume copy that checks cancellation between chunks, so a cancelled backup
/// abandons a large copy promptly instead of running it to completion.
fn copy_file_cancellable(src: &Path, writer: &mut std::fs::File, progress: &BackupProgress) -> Result<()> {
    let mut reader = std::fs::File::open(src)?;
    progress.begin_copy(reader.metadata()?.len());
    let mut buf = vec![0u8; 1024 * 1024];
    let mut copied = 0u64;
    loop {
        progress.ensure_not_cancelled()?;
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        copied += n as u64;
        progress.record_copy(copied);
    }
    Ok(())
}

/// Compacts the closed database at `store_dir`, archives it into `target_dir` as `archive_name`, and returns the file
/// name it was written under.
///
/// A taken name is numbered like any backup's.
///
/// # Errors
///
/// Will return `Err` if an IO error occurs, or if `progress` is cancelled.
pub fn pack_prerestore_snapshot(
    store_dir: &Path,
    target_dir: &Path,
    archive_name: &str,
    settings: &BackupSettings,
    progress: &BackupProgress,
) -> Result<String> {
    progress.set_step("Compacting pre-restore database".to_owned());
    {
        let db = OptimisticTxDatabase::builder(store_dir).open()?;
        for name in db.list_keyspace_names() {
            progress.ensure_not_cancelled()?;
            let keyspace = db.keyspace(&name, KeyspaceCreateOptions::default)?;
            keyspace.inner().rotate_memtable_and_wait()?;
            keyspace.inner().major_compact()?;
        }
        db.persist(PersistMode::SyncAll)?;
    }

    progress.ensure_not_cancelled()?;
    std::fs::create_dir_all(target_dir)?;
    let staging_dir = store_dir.parent().ok_or_else(|| anyhow!("store dir has no parent"))?;

    progress.set_step("Packing pre-restore snapshot".to_owned());
    let landed = pack_and_land(store_dir, staging_dir, target_dir, archive_name, &Retention::scheduled(settings), progress)?;
    // So the UI sees 100% for a bit
    std::thread::sleep(Duration::from_millis(750));
    Ok(landed)
}

/// Aborts before a backup starts unless every volume involved has headroom. The run writes a full export into the
/// staging dir, compresses it into a staged archive, then lands it in the target dir. Each can briefly hold about a
/// source-sized copy, which is why twice the source size must be free on all three. Staging and the archive both live
/// under `temp_dir`, and one check covers them.
fn check_free_space(source_size: u64, source_dir: &Path, target_dir: &Path, temp_dir: &Path) -> Result<()> {
    let required = required_backup_space(source_size);
    for (label, dir) in [("source", source_dir), ("backup target", target_dir), ("staging", temp_dir)] {
        let available = fs4::available_space(dir)
            .map_err(|e| anyhow!("failed to query free space for {label} dir {}: {e}", dir.display()))?;
        if available < required {
            return Err(anyhow!(
                "insufficient free space for backup in {label} dir {}: {} free, need {} (2x source DB size {})",
                dir.display(),
                bytesize::ByteSize(available).display().iec(),
                bytesize::ByteSize(required).display().iec(),
                bytesize::ByteSize(source_size).display().iec(),
            ));
        }
    }
    Ok(())
}

// saturating so a huge DB can't wrap the requirement to a small number
fn required_backup_space(source_size: u64) -> u64 {
    source_size.saturating_mul(2)
}

/// When the space guard fails, deletes existing backups, oldest first, until it passes. It deletes none unless freeing
/// all of them would satisfy the guard on every volume involved. Freed bytes only count toward volumes shared with the
/// backup target.
fn reclaim_backups_for_space(source_size: u64, source_dir: &Path, target_dir: &Path, temp_dir: &Path) -> Result<()> {
    // A pre-migration archive is the only way back from a migration, so making room never deletes one
    let archives = list_backup_archives(target_dir, is_scheduled_archive)?;
    if archives.is_empty() {
        return Ok(());
    }
    let reclaimable: u64 = archives.iter().map(|(_, size)| *size).sum();

    let required = required_backup_space(source_size);
    for dir in [source_dir, temp_dir, target_dir] {
        let credit = if same_volume(dir, target_dir) {
            reclaimable
        } else {
            0
        };
        if fs4::available_space(dir)?.saturating_add(credit) < required {
            return Ok(());
        }
    }

    for (path, _) in &archives {
        if check_free_space(source_size, source_dir, target_dir, temp_dir).is_ok() {
            break;
        }
        std::fs::remove_file(path)?;
        log::warn!("deleted backup {} to free space for a new backup", path.display());
    }
    Ok(())
}

#[cfg(unix)]
fn same_volume(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_volume(a: &Path, b: &Path) -> bool {
    // Drive/UNC prefix of the canonical path; unknown counts as a different volume.
    fn root(p: &Path) -> Option<std::ffi::OsString> {
        Some(p.canonicalize().ok()?.components().next()?.as_os_str().to_os_string())
    }
    match (root(a), root(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Returns the total size in bytes of the files under `dir`, or 0 if it can't be read.
pub fn directory_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            total += directory_size(&entry.path());
        } else if file_type.is_file() {
            total += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    total
}

fn compress_directory(source: &Path, destination: &Path, progress: &BackupProgress) -> Result<()> {
    let file = std::fs::File::create(destination)?;
    let mut encoder = zstd::stream::write::Encoder::new(file, ZSTD_LEVEL)?;
    encoder.long_distance_matching(true)?;
    encoder.window_log(ZSTD_WINDOW_LOG)?;
    let mut archive = tar::Builder::new(encoder);
    push_directory(&mut archive, source, source, progress)?;
    archive.into_inner()?.finish()?.sync_all()?;
    Ok(())
}

fn push_directory<W: std::io::Write>(
    archive: &mut tar::Builder<W>,
    dir: &Path,
    root: &Path,
    progress: &BackupProgress,
) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        progress.ensure_not_cancelled()?;
        let entry = entry?;
        let path = entry.path();
        let name = path.strip_prefix(root)?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            archive.append_dir(name, &path)?;
            push_directory(archive, &path, root, progress)?;
        } else if file_type.is_file() {
            let file = std::fs::File::open(&path)?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&file.metadata()?);
            let reader = CountingReader {
                inner: file,
                progress,
            };
            archive.append_data(&mut header, name, reader)?;
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Backup archive on disk
pub struct BackupEntry {
    /// File name
    pub name: String,
    /// File size in bytes
    pub bytes: u64,
    /// Last modification time
    pub modified: SystemTime,
    /// If `true`, the archive was taken before a restore
    pub prerestore: bool,
}

/// Lists the backup archives in `directory`, newest first, or none if it doesn't exist.
///
/// # Errors
///
/// Will return `Err` if an IO error occurs.
pub fn list_backups(directory: &Path) -> Result<Vec<BackupEntry>> {
    let mut entries = Vec::new();
    let read = match std::fs::read_dir(directory) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
        Err(e) => return Err(e.into()),
    };
    for entry in read {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_backup_archive(name) {
            continue;
        }
        let meta = entry.metadata()?;
        entries.push(BackupEntry {
            name: name.to_owned(),
            bytes: meta.len(),
            modified: meta.modified().unwrap_or(UNIX_EPOCH),
            prerestore: name.contains(".prerestore."),
        });
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.modified));
    Ok(entries)
}

/// The backup archives in `directory` whose names are `of` a kind, oldest first.
fn list_backup_archives(directory: &Path, of: fn(&str) -> bool) -> Result<Vec<(PathBuf, u64)>> {
    let mut archives: Vec<(PathBuf, u64, SystemTime)> = Vec::new();

    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || !path.file_name().and_then(|n| n.to_str()).is_some_and(of) {
            continue;
        }
        let meta = entry.metadata()?;
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        archives.push((path, meta.len(), modified));
    }

    archives.sort_by_key(|(_, _, modified)| *modified);
    Ok(archives.into_iter().map(|(path, size, _)| (path, size)).collect())
}

/// Deletes the oldest archives `retention` counts until its limits hold. The one just landed as `newest` counts toward
/// them, but is never deleted.
fn enforce_retention(directory: &Path, newest: &str, retention: &Retention) -> Result<()> {
    let archives = list_backup_archives(directory, retention.of)?;

    let mut total: u64 = archives.iter().map(|(_, size)| *size).sum();
    let mut count = archives.len();

    for (path, size) in archives.iter().filter(|(path, _)| path.file_name() != Some(newest.as_ref())) {
        let over_count = count > retention.max_backups as usize;
        let over_size = retention.max_size > 0 && total > retention.max_size;
        if !over_count && !over_size {
            break;
        }
        std::fs::remove_file(path)?;
        total = total.saturating_sub(*size);
        count -= 1;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    fn staged(dir: &Path, contents: &str) -> Result<TempPath> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(contents.as_bytes())?;
        Ok(file.into_temp_path())
    }

    fn archive_names(dir: &Path) -> Result<Vec<String>> {
        let mut names: Vec<String> = list_backups(dir)?.into_iter().map(|entry| entry.name).collect();
        names.sort();
        Ok(names)
    }

    #[test]
    fn a_space_stages_once_under_a_valid_name() -> Result<()> {
        use crate::{Slice, StoreSpace};

        let dir = tempfile::tempdir()?;
        let refused = |stage: &dyn Fn(&mut SpaceGroup) -> Result<()>| {
            format!("{:#}", open_test(DatabaseConfig::new(dir.path()), stage).err().expect("the open is refused"))
        };
        let notes =
            |group: &mut SpaceGroup, name: &str| StoreSpace::<u32, Slice>::stage(group, name, Placement::Shared).map(drop);
        let twice = refused(&|group| {
            notes(group, "notes")?;
            notes(group, "notes")
        });
        assert_eq!(twice, "`test/notes` is staged twice, but every space needs a name of its own in its namespace");
        for name in ["", "a.b", "a/b"] {
            let invalid = refused(&|group| notes(group, name));
            assert!(invalid.contains("isn't a space name"), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn archives_landing_under_one_name_are_numbered_and_never_replaced() -> Result<()> {
        let staging = tempfile::tempdir()?;
        let target = tempfile::tempdir()?;
        let contents = ["first", "second", "third"];
        let mut landed = Vec::new();
        for content in contents {
            landed.push(persist_unique(staged(staging.path(), content)?, target.path(), "backup_t.prerestore.tar.zst")?);
        }

        assert_eq!(landed, ["backup_t.prerestore.tar.zst", "backup_t-2.prerestore.tar.zst", "backup_t-3.prerestore.tar.zst"]);
        for (name, content) in landed.iter().zip(contents) {
            assert_eq!(std::fs::read_to_string(target.path().join(name))?, content);
        }
        assert!(list_backups(target.path())?.iter().all(|entry| entry.prerestore));
        Ok(())
    }

    #[test]
    fn retention_never_deletes_the_archive_just_landed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let start = SystemTime::now() - Duration::from_secs(3600);
        // The new archive is the oldest on disk, as a slow copy's time can make it look
        for (seconds, name) in ["new.tar.zst", "a.tar.zst", "b.tar.zst"].into_iter().enumerate() {
            let mut file = File::create(dir.path().join(name))?;
            file.write_all(&[0; 10])?;
            file.set_modified(start + Duration::from_secs(seconds as u64))?;
        }

        let retention = |max_backups, max_size| Retention {
            of: is_scheduled_archive,
            max_backups,
            max_size,
        };
        enforce_retention(dir.path(), "new.tar.zst", &retention(2, 0))?;
        assert_eq!(archive_names(dir.path())?, ["b.tar.zst", "new.tar.zst"]);
        enforce_retention(dir.path(), "new.tar.zst", &retention(5, 5))?;
        assert_eq!(archive_names(dir.path())?, ["new.tar.zst"]);
        Ok(())
    }
}
