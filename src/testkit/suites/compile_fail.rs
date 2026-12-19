//! What doesn't compile, each with the exact message it fails with
//!
//! Every rule the derives and the history check enforce, locks by path outside the testkit, and migrateable's `strict`
//! feature.

use kerros::testkit::compile::{check_app, lock_twin_case};

/// Where apps' crates are built, kept between runs
const TARGET: &str = env!("CARGO_TARGET_TMPDIR");

#[test]
fn each_broken_rule_fails_with_its_message() {
    trybuild::TestCases::new().compile_fail("src/testkit/ui/*.rs");
}

#[test]
fn a_fixture_locked_by_paths_gets_the_lock_and_identity_literals_of_the_same_values_give() {
    trybuild::TestCases::new().pass(lock_twin_case().unwrap());
}

const LOCKED_BY_PATH: &str = r#"
#[derive(kerros::Migration)]
#[migration(group = contacts)]
pub struct Draft {
    #[migration(to = "organizations")]
    orgs: kerros::Rename<kerros::RkyvSpace<u32, String>>,
}

#[derive(kerros::Migration)]
#[migration(group = contacts)]
#[locked(hash = <Draft as kerros::MigrationSpaces>::DECLARATION.hash, after = none)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: kerros::Rename<kerros::RkyvSpace<u32, String>>,
}
"#;

/// An app's crate depending on kerros with its default features, and on migrateable with none, as every build outside
/// the testkit does
#[test]
fn a_lock_by_paths_compiles_only_under_the_testkit() {
    let built = check_app("locked_by_path", LOCKED_BY_PATH, &[], &[], TARGET.as_ref()).unwrap();
    let error = built.stderr;
    assert!(!built.success, "{error}");
    let refusal = "error[E0425]: cannot find function `const_path_lock_needs_testkit` in module \
                   `::kerros::__private::migrateable::__private`";
    assert!(error.contains(refusal), "{error}");
    assert!(error.contains("the item is gated behind the `testkit` feature"), "{error}");
    assert_eq!(error.matches("error[").count(), 1, "only the lock is refused:\n{error}");
}

/// An app's crate depending on kerros as every build outside the testkit does, which has no harness, crash switch or
/// `run_migration` to reach
#[test]
fn the_testkit_is_compiled_out_of_a_build_without_it() {
    let source = "pub use kerros::testkit::run_migration;";
    let built = check_app("without_testkit", source, &[], &[], TARGET.as_ref()).unwrap();
    let error = built.stderr;
    assert!(!built.success, "{error}");
    assert!(error.contains("error[E0432]: unresolved import `kerros::testkit`"), "{error}");
    assert_eq!(error.matches("error[").count(), 1, "{error}");
}

const UNLOCKED: &str = r#"
#[derive(kerros::Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: kerros::Rename<kerros::RkyvSpace<u32, String>>,
}
"#;

/// An app's crate depending on kerros with no feature of its own, and on migrateable with `strict`, as its release
/// builds do
#[test]
fn strict_refuses_an_unlocked_migration_with_no_flag_of_kerros() {
    let built = check_app("strict_app", UNLOCKED, &[], &["strict"], TARGET.as_ref()).unwrap();
    let error = built.stderr;
    assert!(!built.success, "{error}");
    assert!(
        error.contains(
            "migration `RenameOrgs` isn't locked, and migrateable's `strict` feature refuses anything unlocked. Lock it \
             with `migrateable lock`."
        ),
        "{error}"
    );
    assert_eq!(error.matches("error[").count(), 1, "kerros itself has nothing unlocked:\n{error}");
    assert!(!error.contains("warning"), "kerros builds cleanly with its default features:\n{error}");
}
