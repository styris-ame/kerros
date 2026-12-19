//! The crash switch. Every named point (`CrashPoint`) counts its hits, and a crash child aborts the process at the hit
//! of the point it was given, with `std::process::abort`, so nothing it hadn't written to disk survives, as with a real
//! crash.
//!
//! A test hands [`TempStore::crash`] a plain `fn`, the crashing half. The harness starts the test binary again at the
//! [`crash_child!`](crate::crash_child) test, which runs that `fn` on the same store and dies at the point, and the parent
//! then reopens the folder. A `fn` can't be named across processes, but the child is the very same executable, so the
//! harness hands over its offset from a fixed function of the testkit, and the child finds it again from there.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};

use super::store::TempStore;
use crate::crash::CrashPoint;
use crate::schema::Schema;

/// The test a crash child runs
const CRASH_CHILD: &str = "crash_child";

/// The crashing half of a crash test, which runs in the child on the parent's store
pub type CrashBody = fn(&TempStore) -> Result<()>;

const BODY: &str = "TESTKIT_CRASH_BODY";
const POINT: &str = "TESTKIT_CRASH_POINT";
const HIT: &str = "TESTKIT_CRASH_HIT";
const ROOT: &str = "TESTKIT_CRASH_ROOT";

/// What a child prints just before it aborts, followed by the point and its hit
const CRASHING: &str = "kerros testkit: crashing at ";
/// What a child prints when its body ended without the crash
const SURVIVED: &str = "kerros testkit: the crash child got past ";
/// How a child that never crashed exits, so it can't pass for one that did
const SURVIVED_CODE: i32 = 86;

/// The point and hit this process dies at, only ever in a crash child
static ARMED: LazyLock<Option<(CrashPoint, u64)>> = LazyLock::new(|| {
    std::env::var_os(BODY)?;
    let name = std::env::var(POINT).ok()?;
    let point = CrashPoint::ALL.iter().copied().find(|point| point.name() == name)?;
    Some((point, std::env::var(HIT).ok()?.parse().ok()?))
});

/// How often each point was reached in this process, by its place in [`CrashPoint::ALL`]
static HITS: LazyLock<Vec<AtomicU64>> = LazyLock::new(|| CrashPoint::ALL.iter().map(|_| AtomicU64::new(0)).collect());

thread_local! {
    /// Every point this thread reached since [`take_trace`] last ran, in order
    static TRACE: std::cell::RefCell<Vec<CrashPoint>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Every point this thread reached since the last call, in the order it reached them, which shows the order an open
/// goes through its steps in
pub fn take_trace() -> Vec<CrashPoint> {
    TRACE.take()
}

/// Counts a hit of `point`, and dies here if this is the child's point and hit
pub(crate) fn reached(point: CrashPoint) {
    TRACE.with_borrow_mut(|trace| trace.push(point));
    let hit = HITS[point as usize].fetch_add(1, Ordering::Relaxed) + 1;
    if hit == 1 {
        mark_reached(point);
    }
    if *ARMED == Some((point, hit)) {
        // Unbuffered, so it's out before the abort
        eprintln!("{CRASHING}{} (hit {hit})", point.name());
        std::process::abort();
    }
}

/// The folder of a run through the runner where every process, crash children included, leaves an empty file named
/// after each point it reached, and `points` listing every point there is, which the runner reports from
pub const REACHED: &str = "crash-points";

/// Leaves the marker of `point` in the run's folder, the first time this process reaches it
fn mark_reached(point: CrashPoint) {
    static FOLDER: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
        let folder = PathBuf::from(std::env::var_os("TESTKIT_RUN_DIR")?).join(REACHED);
        std::fs::create_dir_all(&folder).ok()?;
        let names: Vec<&str> = CrashPoint::ALL.iter().map(|point| point.name()).collect();
        // Every process writes the same list, so one that loses a race to write it still has it written
        let _ = std::fs::write(folder.join("points"), names.join("\n"));
        Some(folder)
    });
    if let Some(folder) = &*FOLDER {
        let _ = File::create(folder.join(point.name()));
    }
}

/// How often each point has been reached in this process so far, which shows what a run's tests reach
pub fn hits() -> Vec<(CrashPoint, u64)> {
    CrashPoint::ALL.iter().map(|point| (*point, HITS[*point as usize].load(Ordering::Relaxed))).collect()
}

/// The crashing half that only opens the store as the schema `S`, as a release of an app would on its first start
pub fn opening<S: Schema>(store: &TempStore) -> Result<()> {
    store.open::<S>().map(drop)
}

/// Dies at [`CrashPoint::Created`] by creating a store of its own, for a crash body that has to die while it holds
/// something open, like a transaction it hasn't committed. Crash the child at that point's first hit, with a body whose
/// own store already exists, so nothing else reaches it first.
pub fn die_creating_a_store() -> Result<()> {
    opening::<super::world::WorldV1>(&TempStore::new()?)?;
    bail!("Creating a store got past `Created`, so this isn't a crash child armed to die there")
}

/// The function a body's offset is taken from
#[inline(never)]
fn anchor() {}

/// What a crash child left: the point and hit it died at, and everything it printed
#[derive(Debug)]
pub struct Crashed {
    pub point: CrashPoint,
    pub hit: u64,
    pub output: String,
}

/// See [`TempStore::crash`]
pub(crate) fn run_child(store: &TempStore, body: CrashBody, point: CrashPoint, hit: u64) -> Result<Crashed> {
    ensure!(hit > 0, "a point's hits count from 1");
    ensure!(
        !is_open(&store.path())?,
        "The store at {} is open, so a crash child couldn't open it. Drop its database first.",
        store.path().display()
    );
    static CHILDREN: AtomicU64 = AtomicU64::new(0);
    let log = store.root().join(format!("crash-{}.log", CHILDREN.fetch_add(1, Ordering::Relaxed)));
    let output = File::create(&log)?;
    let offset = (body as usize).wrapping_sub(anchor as *const () as usize);
    let mut child = Command::new(std::env::current_exe()?)
        .args([CRASH_CHILD, "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(BODY, offset.to_string())
        .env(POINT, point.name())
        .env(HIT, hit.to_string())
        .env(ROOT, store.root())
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()
        .context("Starting the crash child")?;
    let limit = Duration::from_secs(super::env_or("TESTKIT_CRASH_TIMEOUT", 600));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > limit {
            child.kill()?;
            child.wait()?;
            bail!("The crash child for {} (hit {hit}) ran for over {limit:?}", point.name());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let output = std::fs::read_to_string(&log).unwrap_or_default();
    let crashed = format!("{CRASHING}{} (hit {hit})", point.name());
    // Only an abort right after the marker of this very hit counts, so nothing else can pass for the crash
    if aborted(status) && output.lines().any(|line| line.ends_with(&crashed)) {
        return Ok(Crashed {
            point,
            hit,
            output,
        });
    }
    if output.lines().any(|line| line == "running 0 tests") {
        bail!(
            "The test binary has no `{CRASH_CHILD}` at its root to start a crash child at. Add `kerros::crash_child!();` \
             to its main.rs."
        );
    }
    match status.code() {
        Some(SURVIVED_CODE) => bail!("The crash child never died at {} (hit {hit}):\n{output}", point.name()),
        _ => bail!("The crash child failed before it reached {} (hit {hit}), with {status}:\n{output}", point.name()),
    }
}

/// Whether `status` is how a process that called `std::process::abort` ends: with `__fastfail`'s code on Windows, and
/// SIGABRT elsewhere
fn aborted(status: ExitStatus) -> bool {
    #[cfg(windows)]
    return status.code() == Some(0xC000_0409_u32.cast_signed());
    #[cfg(unix)]
    return std::os::unix::process::ExitStatusExt::signal(&status) == Some(6);
}

/// Whether something holds the store at `path` open, which takes its lock file
fn is_open(path: &Path) -> Result<bool> {
    match File::open(path.join("lock")) {
        Ok(lock) => Ok(lock.try_lock().is_err()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// What [`crash_child!`](crate::crash_child)'s test runs: in a crash child, the body it was handed, on the store it was
/// given, and nothing in any other run
pub fn serve_crash_child() {
    let Some(offset) = std::env::var(BODY).ok().and_then(|offset| offset.parse::<usize>().ok()) else {
        return;
    };
    let (point, hit) = ARMED.expect("a crash child is given a point and a hit");
    let root = PathBuf::from(std::env::var_os(ROOT).expect("a crash child is given its store"));
    // SAFETY: the parent took the offset of a `CrashBody` from `anchor` in this same executable, which keeps its
    // functions at the same distances from each other wherever it's loaded
    let body: CrashBody = unsafe { std::mem::transmute::<usize, CrashBody>((anchor as *const () as usize).wrapping_add(offset)) };
    let result = body(&TempStore::borrowed(root));
    let reached = HITS[point as usize].load(Ordering::Relaxed);
    eprintln!("{SURVIVED}{} (hit {hit}): it was reached {reached} times, and the body returned {result:?}", point.name());
    let _ = std::io::stderr().flush();
    std::process::exit(SURVIVED_CODE);
}
