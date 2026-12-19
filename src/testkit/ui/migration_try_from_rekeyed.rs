use kerros::{Change, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct NarrowKeys {
    #[migration(via = TryFrom)]
    counts: Change<RkyvSpace<u64, u32>, RkyvSpace<u32, u32>>,
}

fn main() {}
