use kerros::{Change, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct NarrowCounts {
    #[migration(via = From)]
    counts: Change<RkyvSpace<u32, u64>, RkyvSpace<u32, u32>>,
}

fn main() {}
