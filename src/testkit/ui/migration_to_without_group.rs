use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
struct RenameOrgs {
    #[migration(space = "contacts/orgs", to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
