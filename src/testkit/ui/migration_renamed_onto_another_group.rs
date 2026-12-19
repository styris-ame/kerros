use kerros::{Migration, Read, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ArchiveOrgs {
    #[migration(space = "email/archive")]
    archive: Read<RkyvSpace<u32, String>>,
    #[migration(to = "email/archive")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
