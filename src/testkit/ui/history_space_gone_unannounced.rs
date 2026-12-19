use kerros::{Discard, Migration, Read, RkyvSpace, Schema, SpaceGroup};

/// `orgs` is still there after it, but nothing removes it later and the schema doesn't declare it
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropLabels {
    orgs: Read<RkyvSpace<u32, String>>,
    labels: Discard<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropLabels])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
