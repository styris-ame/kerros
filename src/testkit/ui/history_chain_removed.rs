#[macro_use]
#[path = "support/locked.rs"]
mod locked;

use kerros::{Discard, Migration, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropLabels {
    labels: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropTags {
    tags: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropFlags {
    flags: Discard<RkyvSpace<u32, bool>>,
}

locked!(First = DropLabels, after = None);
locked!(Second = DropTags, after = Some(identity!(First)));
locked!(Third = DropFlags, after = Some(identity!(Second)));

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

/// `Second` was deleted from the middle of the list
#[derive(Schema)]
#[schema(migrations = [First, Third])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
