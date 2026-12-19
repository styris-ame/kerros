use kerros::{Discard, Migration, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    notes: Discard<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    tags: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropNotes, DropNotes])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
