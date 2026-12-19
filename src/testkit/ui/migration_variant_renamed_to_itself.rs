use kerros::{HeldBlobSpace, Migration, Rename};

#[derive(Migration)]
#[migration(group = files)]
struct KeepBlobs {
    #[migration(variants("originals" = "original", "blobs" = "blobs"))]
    files: Rename<HeldBlobSpace<u32, u32, u8>>,
}

fn main() {}
