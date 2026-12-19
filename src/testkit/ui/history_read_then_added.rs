use kerros::{Add, Build, Discard, Migration, Read, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    tags: Read<RkyvSpace<u32, String>>,
    notes: Discard<RkyvSpace<u32, String>>,
}

/// Adds a space `DropNotes` read, so it was already there
#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddTags {
    tags: Add<RkyvSpace<u32, String>>,
}

impl Migration for AddTags {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: Build::empty(),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    tags: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropNotes, AddTags])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
