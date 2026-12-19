use kerros::{Add, Collision, Migration, Remove, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct SplitTags {
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
    flags: Add<RkyvSpace<u32, bool>>,
}

impl Migration for SplitTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.labels.rekey(|id, label| Ok((id, label))).on_collision(Collision::Fail),
        }
    }
}

fn main() {}
