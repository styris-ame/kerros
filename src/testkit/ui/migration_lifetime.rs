use kerros::{Discard, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct DropNotes<'a> {
    notes: Discard<RkyvSpace<u32, &'a str>>,
}

fn main() {}
