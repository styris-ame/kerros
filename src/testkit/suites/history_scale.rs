//! A history the size of a large app's, 300 spaces and 40 migrations, checked at compile time
//!
//! So the cost of the check shows up here if it grows: the suite compiles it, and times it as an app's crate.

#![allow(dead_code, reason = "the schema is only declared, for the history check to replay")]

use std::time::{Duration, Instant};

use kerros::testkit::compile::check_app;

include!("../ui/support/scale.rs");

const SOURCE: &str = include_str!("../ui/support/scale.rs");

/// Where apps' crates are built, kept between runs
const TARGET: &str = env!("CARGO_TARGET_TMPDIR");

/// The most the history check of 40 migrations over 300 spaces may add to an app's `cargo check`
const MOST: Duration = Duration::from_secs(20);

#[test]
fn a_large_history_replays() {
    assert_eq!(Spaces::MIGRATIONS.len(), 40);
    assert_eq!(Spaces::STATES.len(), 41);
    let widened = |state: &[kerros::GroupDecl]| {
        state
            .iter()
            .flat_map(|group| group.spaces)
            .filter(|space| space.hash == <RkyvSpace<u32, u64> as kerros::SpaceType>::HASH)
            .count()
    };
    // Every space starts as `u32` but the 80 the other groups declare as `u64`, and each migration widens one more
    for (index, state) in Spaces::STATES.iter().enumerate() {
        assert_eq!(state.iter().map(|group| group.spaces.len()).sum::<usize>(), 300);
        assert_eq!(widened(state), 80 + index);
    }
}

/// How long `cargo check` of an app's crate holding `source` takes, its dependencies already built
fn checked_in(name: &str, source: &str) -> Duration {
    let started = Instant::now();
    let built = check_app(name, source, &[], &[], TARGET.as_ref()).unwrap();
    let took = started.elapsed();
    assert!(built.success, "{name} doesn't compile:\n{}", built.stderr);
    took
}

#[test]
fn a_large_history_checks_in_reasonable_time() {
    let schema = "#[schema(migrations = [$($migrated::WidenS0, $migrated::WidenS1, $migrated::WidenS2, \
                  $migrated::WidenS3,)*])]";
    assert!(SOURCE.contains(schema));
    let unmigrated = SOURCE.replace(schema, "");
    // Builds kerros and the rest once, so neither timing below counts them
    checked_in("scale_dependencies", "");

    let without = checked_in("scale_without_history", &unmigrated);
    let with = checked_in("scale", SOURCE);
    let history = with.saturating_sub(without);
    println!(
        "cargo check of 300 spaces: {:.2}s with 40 migrations, {:.2}s without, so the history check takes {:.2}s",
        with.as_secs_f64(),
        without.as_secs_f64(),
        history.as_secs_f64()
    );
    assert!(history < MOST, "the history check takes {history:?}, more than {MOST:?}");
}
