use kerros::{Discard, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
#[migration(group = people)]
struct DropNotes {
    notes: Discard<RkyvSpace<u32, String>>,
}

fn main() {}
