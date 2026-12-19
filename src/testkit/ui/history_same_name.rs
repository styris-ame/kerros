use kerros::{RkyvSpace, Schema, SpaceGroup};

mod contacts {
    use kerros::{Change, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct WidenCounts {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }
}

/// Written against the counts before `contacts::WidenCounts`, under the same name
mod archive {
    use kerros::{Change, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct WidenCounts {
        #[migration(via = From)]
        counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    counts: RkyvSpace<u32, u64>,
}

#[derive(Schema)]
#[schema(migrations = [contacts::WidenCounts, archive::WidenCounts])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
