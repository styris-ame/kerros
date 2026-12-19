use kerros::{Add, Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct LabelsByWideId {
    labels: Read<RkyvSpace<u32, String>>,
    wide: Add<RkyvSpace<u64, String>>,
}

impl Migration for LabelsByWideId {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            wide: old.labels.map(|_, label| Ok(label)),
        }
    }
}

fn main() {}
