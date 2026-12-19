//! kerros's own testkit: stores in throwaway folders, an audit of a store's meta against its trees, a crash switch that
//! kills a child process at a named point, migrations run through the real engine on seeded rows, compile-fail cases,
//! and a world of test types every suite shares.
//!
//! It only builds with the `testkit` feature, which no release turns on. The harness lives here, inside the crate, so it
//! can reach what a store keeps to itself, and the suites under `suites/` and the benchmarks under `benches/` (each one
//! binary, run through `mise run testkit`) only pick sizes and assert.

pub mod audit;
pub mod codec;
pub mod compile;
pub(crate) mod crash;
pub mod migrate;
pub mod probe;
pub mod recovery;
pub mod rng;
pub mod scenarios;
pub mod store;
pub mod world;

use std::path::PathBuf;
use std::str::FromStr;

pub use audit::audit;
pub use crash::{CrashBody, Crashed, die_creating_a_store, hits, opening, serve_crash_child, take_trace};
pub use migrate::{
    Failed, Migrated, MigrationRun, Recorded, Timeline, mismatches, recorded_as, rows, run_migration, typed_space, write_rows,
};
pub use rng::Rng;
pub use store::{Raw, TempStore};

pub use crate::crash::CrashPoint;
pub use crate::migration::DeclarationHash;
use crate::migration::MigrationSpaces;
pub use crate::overseer::testkit as overseer;

/// A migration's identity as a lock names it, `#[locked(hash = …, after = Before::IDENTITY)]`: a locked migration's,
/// which is the same wherever it's listed, or an unlocked one's when it's listed first
pub trait Identity {
    const IDENTITY: u128;
}

impl<M: MigrationSpaces> Identity for M {
    const IDENTITY: u128 = M::DECLARATION.identity(None);
}

/// Defines the test every crash child starts at, `crash_child`, in a suites binary. It does nothing in a run of its own,
/// and the runner leaves it out of every listing and run.
#[macro_export]
macro_rules! crash_child {
    () => {
        /// Where the crash harness starts a child, which runs the body it was handed and dies at the point it was given
        #[test]
        #[ignore = "only the crash harness runs it, in a child process"]
        fn crash_child() {
            $crate::testkit::serve_crash_child();
        }
    };
}

/// A knob read from the environment, so a run can be scaled up without editing the test
pub fn env_or<T: FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|value| value.parse().ok()).unwrap_or(default)
}

/// The run's seed, which `mise run testkit --seed` sets and every failure report repeats
pub fn seed() -> u64 {
    env_or("TESTKIT_SEED", 1)
}

/// The sizes the stress tests and benchmarks run at, ten thousand, a hundred thousand and a million rows, or those
/// `TESTKIT_SIZES` names, like `1000,10000`
pub fn sizes() -> Vec<usize> {
    let wanted: String = env_or("TESTKIT_SIZES", String::new());
    let picked: Vec<usize> = wanted.split(',').filter_map(|size| size.trim().parse().ok()).collect();
    match picked.is_empty() {
        true => vec![10_000, 100_000, 1_000_000],
        false => picked,
    }
}

/// The folder the runner gave this run, which it deletes once cargo exits, or the system's temporary folder in a run
/// that didn't come through the runner
pub fn run_dir() -> PathBuf {
    std::env::var_os("TESTKIT_RUN_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

/// Fails listing `problems`, the first few of them in full, or prints that there were none
pub fn assert_none(what: &str, problems: &[String]) {
    println!("{what}: {} problems", problems.len());
    let shown: Vec<&String> = problems.iter().take(40).collect();
    let more = problems.len().saturating_sub(shown.len());
    let more = match more {
        0 => String::new(),
        more => format!("\n…and {more} more"),
    };
    assert!(
        problems.is_empty(),
        "{what} found {} problems:\n{}{more}",
        problems.len(),
        shown.iter().map(|problem| problem.as_str()).collect::<Vec<_>>().join("\n")
    );
}
