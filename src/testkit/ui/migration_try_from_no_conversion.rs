use kerros::{Change, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ParseCounts {
    #[migration(via = TryFrom)]
    counts: Change<RkyvSpace<u32, String>, RkyvSpace<u32, u32>>,
}

fn main() {}
