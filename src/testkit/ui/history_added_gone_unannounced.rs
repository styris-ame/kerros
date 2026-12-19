use kerros::{Add, Build, Migration, RkyvSpace, Schema, SpaceGroup};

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

/// The field was deleted again, with no migration
#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [AddTags])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
