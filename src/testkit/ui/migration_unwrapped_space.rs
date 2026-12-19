use kerros::{Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ReadNotes {
    notes: RkyvSpace<u32, String>,
}

fn main() {}
