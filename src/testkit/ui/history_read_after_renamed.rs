use kerros::{Add, Migration, Read, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

/// Reads the orgs by the name they had before `RenameOrgs`
#[derive(Migration)]
#[migration(group = contacts)]
pub struct OrgRegions {
    orgs: Read<RkyvSpace<u32, String>>,
    regions: Add<RkyvSpace<u32, String>>,
}

impl Migration for OrgRegions {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            regions: old.orgs.map(|_, org| Ok(org)),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    organizations: RkyvSpace<u32, String>,
    regions: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [RenameOrgs, OrgRegions])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
