use kerros::{Migration, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

/// Declares the space under its old name, as if the rename were never written
#[derive(SpaceGroup)]
pub struct ContactSpaces {
    orgs: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [RenameOrgs])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
