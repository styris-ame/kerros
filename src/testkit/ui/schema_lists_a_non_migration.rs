use kerros::{RkyvSpace, Schema, SpaceGroup};

pub struct NotAMigration;

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [NotAMigration])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
