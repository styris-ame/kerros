use kerros::{Migration, Read, Remove, Rename, RkyvSpace};

/// A rename and a read build nothing either
#[derive(Migration)]
#[migration(group = contacts)]
struct TidyOrgs {
    tags: Read<RkyvSpace<u32, String>>,
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    labels: Remove<RkyvSpace<u32, String>>,
}

fn main() {}
