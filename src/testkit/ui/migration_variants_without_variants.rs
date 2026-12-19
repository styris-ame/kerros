use kerros::{LargeBlobSpace, Migration, Rename};

#[derive(Migration)]
#[migration(group = files)]
struct RenameBlobVariants {
    #[migration(to = "previews", variants("blobs" = "display"))]
    thumbnails: Rename<LargeBlobSpace<u32>>,
}

fn main() {}
