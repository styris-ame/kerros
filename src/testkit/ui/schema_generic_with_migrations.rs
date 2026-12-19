use kerros::{Discard, Migration, RkyvSpace, Schema};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    notes: Discard<RkyvSpace<u32, String>>,
}

#[derive(Schema)]
#[schema(migrations = [DropNotes])]
pub struct Spaces<G> {
    contacts: G,
}

fn main() {}
