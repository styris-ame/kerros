use kerros::{LargeBlobSpace, Migration, Read};

#[derive(Migration)]
#[migration(group = files)]
struct ReadBlobs {
    blobs: Read<LargeBlobSpace<u32>>,
}

fn main() {}
