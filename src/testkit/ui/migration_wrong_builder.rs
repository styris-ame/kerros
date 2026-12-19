use kerros::{Add, Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct CountTags {
    labels: Read<RkyvSpace<u32, String>>,
    counts: Add<RkyvSpace<u32, u32>>,
}

impl Migration for CountTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            counts: old.labels.map(|_, label| Ok(label.len() as u64)),
        }
    }
}

fn main() {}
