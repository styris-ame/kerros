use kerros::{Change, LargeBlobSpace, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = files)]
struct BlobsFromRows {
    #[migration(via = From)]
    files: Change<RkyvSpace<u32, String>, LargeBlobSpace<u32>>,
}

fn main() {}
