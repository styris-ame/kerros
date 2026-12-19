use kerros::{Change, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct WidenKeys {
    #[migration(via = From)]
    counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u64, u32>>,
}

fn main() {}
