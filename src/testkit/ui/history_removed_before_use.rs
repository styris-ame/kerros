use kerros::{Discard, Migration, Read, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropLabels {
    labels: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    labels: Read<RkyvSpace<u32, String>>,
    notes: Discard<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    labels: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropLabels, DropNotes])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
