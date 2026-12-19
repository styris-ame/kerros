use kerros::{Add, Migration, Read, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct TagContacts {
    contacts: Read<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    contacts: RkyvSpace<u32, String>,
    tags: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [TagContacts])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
