use kerros::{Migration, Rename, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

impl Migration for RenameOrgs {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {}
}

fn main() {}
