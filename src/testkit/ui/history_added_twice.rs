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

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddTagsAgain {
    tags: Add<RkyvSpace<u32, String>>,
}

impl Migration for AddTagsAgain {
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
#[schema(migrations = [AddTags, AddTagsAgain])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
