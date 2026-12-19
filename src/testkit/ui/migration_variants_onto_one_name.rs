use kerros::{HeldBlobSpace, Migration, Rename};

#[derive(Migration)]
#[migration(group = files)]
struct MergeVariants {
    #[migration(variants("blobs" = "display", "originals" = "display"))]
    files: Rename<HeldBlobSpace<u32, u32, u8>>,
}

fn main() {}
