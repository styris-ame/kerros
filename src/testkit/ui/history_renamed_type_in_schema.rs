use kerros::{Migration, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

/// A rename keeps the type, so the schema's has to be the old one
#[derive(SpaceGroup)]
pub struct ContactSpaces {
    organizations: RkyvSpace<u32, Vec<u8>>,
}

#[derive(Schema)]
#[schema(migrations = [RenameOrgs])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
