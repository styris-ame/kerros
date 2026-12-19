use kerros::{Change, Discard, Migration, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct WidenCounts {
    #[migration(via = From)]
    counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

/// Written against the counts before `WidenCounts`
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropCounts {
    counts: Discard<RkyvSpace<u32, u32>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [WidenCounts, DropCounts])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
