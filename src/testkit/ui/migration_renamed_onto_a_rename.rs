use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct MergeNames {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    #[migration(to = "organizations")]
    companies: Rename<RkyvSpace<u32, String>>,
}

fn main() {}
