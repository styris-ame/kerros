use kerros::{Discard, Migration, Read, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    organizations: Read<RkyvSpace<u32, String>>,
    notes: Discard<RkyvSpace<u32, String>>,
}

/// Renames onto a name `DropNotes` read, so it was already taken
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
#[schema(migrations = [DropNotes, RenameOrgs])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
