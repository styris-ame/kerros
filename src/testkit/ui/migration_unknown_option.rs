use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct RenameOrgs {
    #[migration(rename = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
