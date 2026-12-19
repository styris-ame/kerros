use kerros::{Add, Build, Migration, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddOrganizations {
    organizations: Add<RkyvSpace<u32, String>>,
}

impl Migration for AddOrganizations {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            organizations: Build::empty(),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    organizations: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [AddOrganizations, RenameOrgs])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
