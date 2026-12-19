use kerros::{Add, Change, Migration, Remove, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct SplitTags {
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
}

impl Migration for SplitTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.labels.map(|_, label| Ok(label)),
        }
    }
}

/// Still trims the labels `SplitTags` took over
#[derive(Migration)]
#[migration(group = contacts)]
pub struct TrimLabels {
    labels: Change<RkyvSpace<u32, String>, RkyvSpace<u32, String>>,
}

impl Migration for TrimLabels {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            labels: old.labels.map(|_, label| Ok(label.trim().to_owned())),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    tags: RkyvSpace<u32, String>,
    labels: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [SplitTags, TrimLabels])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
