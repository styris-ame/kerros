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

locked!(First = DropLabels, after = None);
locked!(AlsoFirst = DropTags, after = None);

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [First, AlsoFirst])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
