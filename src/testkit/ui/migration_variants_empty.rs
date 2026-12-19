use kerros::{HeldBlobSpace, Migration, Rename};

#[derive(Migration)]
#[migration(group = files)]
struct NoVariants {
    #[migration(variants())]
    files: Rename<HeldBlobSpace<u32, u32, u8>>,
}

fn main() {}
