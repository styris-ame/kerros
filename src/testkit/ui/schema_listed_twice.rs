use kerros::{Discard, Migration, RkyvSpace, Schema, SpaceGroup};

mod contacts {
    use kerros::{Discard, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct DropNotes {
        notes: Discard<RkyvSpace<u32, String>>,
    }
}

pub use contacts::DropNotes as DropOldNotes;

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropLabels {
    labels: Discard<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    tags: RkyvSpace<u32, String>,
}

/// The same migration under another name
#[derive(Schema)]
#[schema(migrations = [contacts::DropNotes, DropLabels, DropOldNotes])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
