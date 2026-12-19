use kerros::{HeldBlobSpace, Migration, Rename};

#[derive(Migration)]
#[migration(group = files)]
struct DottedVariant {
    #[migration(variants("blobs" = "display.small"))]
    files: Rename<HeldBlobSpace<u32, u32, u8>>,
}

fn main() {}
