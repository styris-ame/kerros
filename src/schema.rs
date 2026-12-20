//! Schemas, the space groups a database holds.

use anyhow::Result;

use crate::database::{DatabaseInitializer, SpaceGroup};
use crate::layout::MigrationRunner;
use crate::migration::MigrationDecl;
use crate::placement::Placement;

/// Spaces of a database, as a `#[derive(Schema)]` struct of space groups each named by its field
///
/// `#[schema(migrations = [...])]` lists every migration, oldest first, checked at compile time. Once
/// `migrateable prune` has pruned them, `#[schema(after = 0x…)]` holds where the list starts.
///
/// # Examples
///
/// ```
/// use kerros::prelude::*;
/// use kerros::{Database, DatabaseConfig, RkyvSpace, Schema, SpaceGroup};
///
/// #[derive(SpaceGroup)]
/// struct ContactSpaces {
///     notes: RkyvSpace<u32, String>,
/// }
///
/// #[derive(Schema)]
/// struct Spaces {
///     contacts: ContactSpaces,
/// }
///
/// # fn main() -> anyhow::Result<()> {
/// # let dir = tempfile::tempdir()?;
/// let database = Database::<Spaces>::open(DatabaseConfig::new(dir.path()))?;
/// let mut tx = database.write_tx()?;
/// database.contacts.notes.insert(&mut tx, 1, &"Called back".to_owned())?;
/// tx.commit()??;
/// # Ok(())
/// # }
/// ```
///
/// An open backs up the database and runs the migrations it lacks. A new database runs none.
///
/// ```
/// use kerros::prelude::*;
/// use kerros::{BackupSettings, Change, Database, DatabaseConfig, Migration, NoTx, RkyvSpace, Schema, SpaceGroup};
///
/// #[derive(SpaceGroup)]
/// pub struct Narrow {
///     counts: RkyvSpace<u32, u32>,
/// }
///
/// #[derive(SpaceGroup)]
/// pub struct Wide {
///     counts: RkyvSpace<u32, u64>,
/// }
///
/// #[derive(Migration)]
/// #[migration(group = contacts)]
/// pub struct WidenCounts {
///     #[migration(via = From)]
///     counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
/// }
///
/// /// The schema before `WidenCounts` was written
/// #[derive(Schema)]
/// struct Before {
///     contacts: Narrow,
/// }
///
/// #[derive(Schema)]
/// #[schema(migrations = [WidenCounts])]
/// struct Spaces {
///     contacts: Wide,
/// }
///
/// # fn main() -> anyhow::Result<()> {
/// # let (dir, backups) = (tempfile::tempdir()?, tempfile::tempdir()?);
/// let settings = BackupSettings::new(backups.path().to_owned(), 4, 0);
/// let config = || DatabaseConfig::new(dir.path()).backup(&settings).back_up_before_migrations(true);
/// let before = Database::<Before>::open(config())?;
/// let mut tx = before.write_tx()?;
/// before.contacts.counts.insert(&mut tx, 1, &7)?;
/// tx.commit()??;
/// drop(before);
///
/// let database = Database::<Spaces>::open(config())?;
/// assert_eq!(database.contacts.counts.len(&NoTx)?, 1);
/// assert!(backups.path().join("pre-migration-1.tar.zst").exists());
/// # Ok(())
/// # }
/// ```
pub trait Schema: Sized {
    /// Every migration, in the order they run
    const MIGRATIONS: &'static [MigrationDecl];
    /// Spaces before the first migration and after each one, the last being the schema's own
    const STATES: &'static [&'static [GroupDecl]];
    /// How an open runs each migration of [`MIGRATIONS`](Self::MIGRATIONS)
    #[doc(hidden)]
    const RUNNERS: &'static [MigrationRunner];
    /// The identity of the newest migration pruned from the front of the list, from `#[schema(after = …)]`, which
    /// `migrateable prune` writes. The list starts after it, so it stands in for the first listed migration's `after`,
    /// and lets every migration be pruned.
    const AFTER: Option<u128> = None;

    #[doc(hidden)]
    fn stage(initializer: &mut DatabaseInitializer) -> Result<Self>;

    /// Where the schema places the space `full_name`, which is where a migration builds it, or `None` when it declares
    /// no such space of rows
    #[doc(hidden)]
    fn placement(full_name: &str) -> Option<Placement>;
}

/// Spaces of a group at one point of the history
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupDecl {
    /// Name of the group, its field in the schema
    pub name: &'static str,
    /// Spaces of the group
    pub spaces: &'static [SpaceDecl],
}

/// Space of a group, as `#[derive(SpaceGroup)]` declares it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceDecl {
    /// Name of the space in its group
    pub name: &'static str,
    /// [`SpaceType::HASH`](crate::SpaceType::HASH) of its type
    pub hash: u128,
    /// If `true`, the space is derived
    pub derived: bool,
    /// Type as written
    pub type_text: &'static str,
}

/// A struct of spaces, which `#[derive(SpaceGroup)]` implements
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a space group",
    label = "every field of a schema is a space group",
    note = "derive `SpaceGroup` on it"
)]
pub trait StageGroup: Sized {
    /// Every space of the group, in the order of its fields
    const SPACES: &'static [SpaceDecl];

    /// Stages each space in `group`, in the order of the fields
    fn stage(group: &mut SpaceGroup<'_>) -> Result<Self>;

    /// Where the group places its space `name`, or `None` when it has no such space of rows
    fn placement(name: &str) -> Option<Placement>;
}
