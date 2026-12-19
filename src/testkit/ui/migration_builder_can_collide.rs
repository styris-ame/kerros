use kerros::{Add, Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct IndexLabels {
    labels: Read<RkyvSpace<u32, String>>,
    by_label: Add<RkyvSpace<String, u32>>,
}

impl Migration for IndexLabels {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            by_label: old.labels.rekey(|id, label| Ok((label, id))),
        }
    }
}

fn main() {}
