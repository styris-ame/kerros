use kerros::{Change, Migration, RkyvSpace, Schema, SpaceGroup};

/// `contacts` misspelled, which isn't checked against the schema's groups, since a later migration may have renamed
/// the group. The spaces it names don't fit the history, so the replay refuses it.
#[derive(Migration)]
#[migration(group = contcts)]
pub struct AddRememberMe {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    contacts: RkyvSpace<u32, u64>,
}

#[derive(Schema)]
#[schema(migrations = [AddRememberMe])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
