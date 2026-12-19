use kerros::{Add, Build, HeldBlobSpace, Migration, Remove, RkyvSpace};

#[derive(Migration)]
#[migration(group = files)]
struct FilesIntoRows {
    files: Remove<HeldBlobSpace<u32, u32, u32>>,
    names: Add<RkyvSpace<u32, String>>,
}

impl Migration for FilesIntoRows {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            names: Build::empty(),
        }
    }
}

fn main() {}
