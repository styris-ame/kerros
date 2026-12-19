use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct RenameOrgs {
    #[migration(to = "orgs.old")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
