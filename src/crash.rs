//! The points an open can die at, each named, so a test can stop it at one as if the process had died there. In a build
//! without the `testkit` feature they do nothing and cost nothing. With it, the testkit's crash switch aborts the process
//! at the hit of the point a crash child was given (see `testkit::crash`), and kerros's own unit tests can make a point
//! fail the open instead.

macro_rules! points {
    ($($(#[doc = $doc:literal])* $point:ident,)*) => {
        /// A point an open can die at, in the order an open reaches them
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum CrashPoint {
            $($(#[doc = $doc])* $point,)*
        }

        #[cfg(feature = "testkit")]
        impl CrashPoint {
            /// Every point, in order
            pub const ALL: &[CrashPoint] = &[$(Self::$point,)*];

            /// Returns the point's name.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$point => stringify!($point),)*
                }
            }
        }
    };
}

points! {
    /// A fresh store's `meta` is written, but not synced
    Creating,
    /// A fresh store has been created, but none of its spaces
    Created,
    /// The cleanup of a migration that didn't commit has removed some of its targets' rows, and not synced
    Emptying,
    /// The cleanup of a migration that didn't commit has emptied its ids, but not handed them back
    Emptied,
    /// The cleanup of a migration that didn't commit is done, and the backup not started
    CleanedUp,
    /// The pre-migration backup has copied the store into its staging folder, but not packed it or landed it
    BackingUp,
    /// The pre-migration backup has landed, but isn't recorded
    BackedUp,
    /// The pre-migration backup is recorded, and no migration has started
    BackupRecorded,
    /// A migration has described its targets, but written nothing
    Described,
    /// A migration has written the record of its targets' ids, but not synced it
    Reserving,
    /// A migration has reserved its targets' ids and synced the record, but created nothing under them
    Reserved,
    /// A migration has committed a batch of its targets' rows, and not the last
    Building,
    /// A migration has built its targets, but not committed
    Built,
    /// A migration has committed, but not synced
    MigrationCommitted,
    /// A migration has synced its commit, but not freed what it replaced
    MigrationSynced,
    /// A migration has freed what it replaced, and nothing after it has started
    MigrationFreed,
    /// Staging has recorded the new, emptied and dropped spaces, and moved nothing
    Staged,
    /// A move has committed a batch of its copy, and not the last
    Copying,
    /// A move has copied everything, but not committed the last batch with the space's entry
    Copied,
    /// A move has committed, but not synced
    Committed,
    /// A move has synced, but not freed its source
    Synced,
    /// `finish` has forgotten the trees no entry names, but not dropped them or swept `shared`
    Unrecorded,
    /// `finish` has dropped trees, but not swept `shared`
    TreesDropped,
    /// `finish` has swept `shared`, but not recorded that it's owed no sweep
    Swept,
}

/// Marks `point` as reached. It's where a test can stop the open as if the process had died there.
#[inline(always)]
pub(crate) fn reached(point: CrashPoint) -> anyhow::Result<()> {
    #[cfg(feature = "testkit")]
    crate::testkit::crash::reached(point);
    #[cfg(test)]
    if CRASH_AT.get() == Some(point) {
        anyhow::bail!("Crashed at {point:?}");
    }
    let _ = point;
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Where this thread's next open stops, failing with an error, as a unit test's stand-in for the process dying there
    pub(crate) static CRASH_AT: std::cell::Cell<Option<CrashPoint>> = const { std::cell::Cell::new(None) };
}
