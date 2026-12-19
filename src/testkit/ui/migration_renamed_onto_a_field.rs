use kerros::{Discard, Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ReplaceOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    organizations: Discard<RkyvSpace<u32, String>>,
}

fn main() {}
