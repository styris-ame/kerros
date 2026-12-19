//! The app's six releases, each a module with its own groups and schema, as successive versions of the app would have

use anyhow::Result;
use kerros::Database;
use kerros::testkit::{CrashBody, Recorded, TempStore, opening, recorded_as};

/// A release of the app
pub struct Release {
    pub number: usize,
    /// The position its list ends at, where it leaves a store
    pub position: usize,
    /// The position its first listed migration comes after, which a store has to be at or past
    pub start: usize,
    pub open: CrashBody,
    /// Opens a store this release opened already, with every space staged by name
    pub recorded: fn(&TempStore) -> Result<Database<Recorded>>,
}

impl Release {
    /// The name of the first migration it lists, if it lists any
    pub fn first(&self) -> Option<&'static str> {
        (self.start < self.position).then(|| super::NAMES[self.start + 1])
    }
}

macro_rules! release {
    ($module:ident, $number:literal, $position:literal, $start:literal) => {
        Release {
            number: $number,
            position: $position,
            start: $start,
            open: opening::<$module::Version>,
            recorded: recorded_as::<$module::Version>,
        }
    };
}

pub const RELEASES: [Release; 6] = [
    release!(r1, 1, 0, 0),
    release!(r2, 2, 2, 0),
    release!(r3, 3, 4, 0),
    release!(r4, 4, 6, 0),
    release!(r5, 5, 8, 2),
    release!(r6, 6, 10, 4),
];

pub mod r1 {
    use kerros::testkit::world::dedicated;
    use kerros::{Schema, SpaceGroup};

    use super::super::*;

    #[derive(SpaceGroup)]
    pub struct App {
        pub contacts: Contacts1,
        #[space(options = dedicated())]
        pub notes: Notes1,
        pub tags: Text,
    }

    #[derive(SpaceGroup)]
    pub struct Archive {
        pub events: Events,
        pub old: Events,
    }

    /// The first release, before any migration
    #[derive(Schema)]
    pub struct Version {
        pub app: App,
        pub archive: Archive,
    }
}

pub mod r2 {
    use kerros::testkit::world::dedicated;
    use kerros::{Schema, SpaceGroup};

    use super::super::drafts::{AddEmails, PinNotes};
    use super::super::*;

    #[derive(SpaceGroup)]
    pub struct App {
        pub contacts: Contacts2,
        #[space(options = dedicated())]
        pub notes: Notes2,
        pub tags: Text,
    }

    #[derive(Schema)]
    #[schema(migrations = [AddEmails, PinNotes])]
    pub struct Version {
        pub app: App,
        pub archive: super::r1::Archive,
    }
}

pub mod r3 {
    use kerros::testkit::world::dedicated;
    use kerros::{Schema, SpaceGroup};

    use super::super::drafts::{RenameTags, SplitNotes};
    use super::super::locked::{AddEmails, PinNotes};
    use super::super::*;

    #[derive(SpaceGroup)]
    pub struct App {
        pub contacts: Contacts2,
        pub pinned: Notes2,
        #[space(options = dedicated())]
        pub loose: Notes2,
        pub labels: Text,
    }

    #[derive(Schema)]
    #[schema(migrations = [AddEmails, PinNotes, RenameTags, SplitNotes])]
    pub struct Version {
        pub app: App,
        pub archive: super::r1::Archive,
    }
}

pub mod r4 {
    use kerros::testkit::world::dedicated;
    use kerros::{Schema, SpaceGroup};

    use super::super::drafts::{CountNotes, TrimEvents};
    use super::super::locked::{AddEmails, PinNotes, RenameTags, SplitNotes};
    use super::super::*;

    /// The labels move into a tree of their own, which needs no migration
    #[derive(SpaceGroup)]
    pub struct App {
        pub contacts: Contacts3,
        pub pinned: Notes2,
        #[space(options = dedicated())]
        pub loose: Notes2,
        #[space(options = dedicated())]
        pub labels: Text,
    }

    #[derive(SpaceGroup)]
    pub struct Archive {
        pub events: Events,
    }

    #[derive(Schema)]
    #[schema(migrations = [AddEmails, PinNotes, RenameTags, SplitNotes, CountNotes, TrimEvents])]
    pub struct Version {
        pub app: App,
        pub archive: Archive,
    }
}

pub mod r5 {
    use kerros::testkit::world::dedicated;
    use kerros::{Schema, SpaceGroup};

    use super::super::drafts::{FoldLooseNotes, LabelsByName};
    use super::super::locked::{CountNotes, RenameTags, SplitNotes, TrimEvents};
    use super::super::*;

    #[derive(SpaceGroup)]
    pub struct App {
        pub contacts: Contacts3,
        pub pinned: Notes2,
        #[space(options = dedicated())]
        pub labels: Labels,
    }

    /// `AddEmails` and `PinNotes` pruned
    #[derive(Schema)]
    #[schema(migrations = [RenameTags, SplitNotes, CountNotes, TrimEvents, LabelsByName, FoldLooseNotes])]
    pub struct Version {
        pub app: App,
        pub archive: super::r4::Archive,
    }
}

pub mod r6 {
    use kerros::{Schema, SpaceGroup};

    use super::super::drafts::{AssignOrgs, RenameEvents};
    use super::super::locked::{CountNotes, FoldLooseNotes, LabelsByName, TrimEvents};
    use super::super::*;

    #[derive(SpaceGroup)]
    pub struct Archive {
        pub history: Events,
    }

    /// Every migration up to `SplitNotes` pruned
    #[derive(Schema)]
    #[schema(migrations = [CountNotes, TrimEvents, LabelsByName, FoldLooseNotes, RenameEvents, AssignOrgs])]
    pub struct Version {
        pub app: super::r5::App,
        pub archive: Archive,
    }
}

#[test]
fn the_locked_copies_have_the_identities_the_drafts_ran_under() {
    use kerros::testkit::Identity;

    use super::locked;

    let locked = [
        locked::AddEmails::IDENTITY,
        locked::PinNotes::IDENTITY,
        locked::RenameTags::IDENTITY,
        locked::SplitNotes::IDENTITY,
        locked::CountNotes::IDENTITY,
        locked::TrimEvents::IDENTITY,
        locked::LabelsByName::IDENTITY,
        locked::FoldLooseNotes::IDENTITY,
        locked::RenameEvents::IDENTITY,
        locked::AssignOrgs::IDENTITY,
    ];
    for (position, identity) in locked.into_iter().enumerate() {
        assert_eq!(Some(identity), super::identity(position + 1), "`{}`", super::NAMES[position + 1]);
    }
}

/// Each release's position in the table is where its own list ends: a store it creates records the migration there.
/// The model holds each start to the list, since every refusal's message names it.
#[test]
fn every_release_starts_and_ends_where_the_table_says() -> Result<()> {
    for release in &RELEASES {
        let store = TempStore::new()?;
        (release.open)(&store)?;
        let last = store.raw()?.meta()?.last_migration.map(|last| (last.identity, last.name));
        let expected = super::identity(release.position).map(|identity| (identity, super::NAMES[release.position].to_owned()));
        assert_eq!(last, expected, "a store release {} creates", release.number);
    }
    Ok(())
}
