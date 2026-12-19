use kerros::{Change, Migration, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddRememberMe {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    contacts: RkyvSpace<u32, u8>,
}

#[derive(Schema)]
#[schema(migrations = [AddRememberMe])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
