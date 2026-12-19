use kerros::{Migration, Rename, SearchSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct RenameSearch {
    #[migration(to = "index")]
    search: Rename<SearchSpace<u32>>,
}

fn main() {}
