use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct KeepOrgs {
    #[migration(to = "contacts/orgs")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
