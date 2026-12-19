//! What's checked by compiling: crates of an app's built apart with the features it would have, and the lock twin, a
//! pair of migrations locked by paths to consts in one module and by the same values as literals in another.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

#[cfg(not(trybuild))]
use crate::testkit::{DeclarationHash, Identity};

// Left out of trybuild's builds, as the world's migrations are
#[cfg(not(trybuild))]
include!("ui/support/twin.rs");

/// The lock twin's migrations as a test's fixtures are locked: by paths to consts, which only the testkit allows
#[cfg(not(trybuild))]
pub mod twin {
    use crate::testkit::{DeclarationHash, Identity};

    twin!((hash = First::DECLARATION_HASH, after = none), (hash = Second::DECLARATION_HASH, after = First::IDENTITY));
}

/// A case for trybuild to run, written into the run's folder, that declares [`twin`]'s migrations again with literal
/// locks of the values its paths name, and fails unless both get the same locks and identities. The literals are only
/// ever written into the run's folder, never into a source file.
#[cfg(not(trybuild))]
pub fn lock_twin_case() -> Result<std::path::PathBuf> {
    let (first, second) = (twin::First::DECLARATION_HASH, twin::Second::DECLARATION_HASH);
    let (first_identity, second_identity) = (twin::First::IDENTITY, twin::Second::IDENTITY);
    let source = format!(
        r#"{macro_source}
mod by_path {{
    use kerros::testkit::{{DeclarationHash, Identity}};

    twin!((hash = First::DECLARATION_HASH, after = none), (hash = Second::DECLARATION_HASH, after = First::IDENTITY));
}}

mod by_literal {{
    twin!(({first:#x}, after = none), ({second:#x}, after = {first_identity:#x}));
}}

fn main() {{
    use kerros::MigrationSpaces;
    use kerros::testkit::Identity;

    assert_eq!(by_path::First::DECLARATION.lock, by_literal::First::DECLARATION.lock);
    assert_eq!(by_path::Second::DECLARATION.lock, by_literal::Second::DECLARATION.lock);
    assert_eq!(<by_path::First as Identity>::IDENTITY, <by_literal::First as Identity>::IDENTITY);
    assert_eq!(<by_path::Second as Identity>::IDENTITY, <by_literal::Second as Identity>::IDENTITY);
    assert_eq!(<by_literal::Second as Identity>::IDENTITY, {second_identity:#x});
}}
"#,
        macro_source = include_str!("ui/support/twin.rs"),
    );
    let case = super::run_dir().join("lock_twin.rs");
    std::fs::write(&case, source)?;
    Ok(case)
}

/// What compiling an app's crate printed, and whether it compiled
pub struct Built {
    pub success: bool,
    pub stderr: String,
}

/// Checks a crate of an app's, whose `src/lib.rs` is `source`, as its own package depending on kerros with its default
/// features and `kerros_features`, and on migrateable with `migrateable_features`. It's built in `target`, kept between
/// runs, and the local migrateable is patched in as kerros's own `Cargo.toml` does, since a build only takes its own
/// crate's patches.
pub fn check_app(
    name: &str,
    source: &str,
    kerros_features: &[&str],
    migrateable_features: &[&str],
    target: &Path,
) -> Result<Built> {
    let kerros = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = super::run_dir().join("apps").join(name);
    std::fs::create_dir_all(root.join("src"))?;
    let path = |path: &Path| path.display().to_string().replace('\\', "/");
    let manifest = format!(
        r#"[package]
name = "{name}"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
kerros = {{ path = "{kerros}", features = {kerros_features:?} }}
migrateable = {{ git = "https://github.com/styris-ame/migrateable-rs", features = {migrateable_features:?} }}

[patch."https://github.com/styris-ame/migrateable-rs"]
migrateable = {{ path = "{migrateable}" }}
migrateable_lock = {{ path = "{migrateable}/migrateable_lock" }}
"#,
        kerros = path(kerros),
        migrateable = path(&kerros.join("../migrateable-rs")),
    );
    std::fs::write(root.join("Cargo.toml"), manifest)?;
    std::fs::write(root.join("src/lib.rs"), source)?;
    // kerros's own lock file, so resolving the app needs no network
    std::fs::copy(kerros.join("Cargo.lock"), root.join("Cargo.lock"))?;
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = Command::new(cargo)
        .args(["check", "--quiet"])
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", target.join("apps"))
        .output()
        .with_context(|| format!("Checking the app `{name}`"))?;
    Ok(Built {
        success: output.status.success(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}
