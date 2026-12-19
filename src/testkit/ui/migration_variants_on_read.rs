use kerros::{Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = files)]
struct ReadVariants {
    #[migration(variants("blobs" = "display"))]
    names: Read<RkyvSpace<u32, String>>,
}

fn main() {}
