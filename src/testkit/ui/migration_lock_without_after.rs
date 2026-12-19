use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
#[locked(0x1)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
