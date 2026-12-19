use kerros::testkit::{DeclarationHash, Identity};
use kerros::{Discard, Migration, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
#[locked(hash = DropLabels::DECLARATION_HASH, after = none)]
pub struct DropLabels {
    labels: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
#[locked(hash = DropTags::DECLARATION_HASH, after = DropLabels::IDENTITY)]
pub struct DropTags {
    tags: Discard<RkyvSpace<u32, String>>,
}

/// Still being written, but listed between two locked migrations
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropFlags {
    flags: Discard<RkyvSpace<u32, bool>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropLabels, DropFlags, DropTags])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
