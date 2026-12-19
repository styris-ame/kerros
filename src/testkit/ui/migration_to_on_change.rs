use kerros::{Change, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct WidenCounts {
    #[migration(via = From, to = "tallies")]
    counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

fn main() {}
