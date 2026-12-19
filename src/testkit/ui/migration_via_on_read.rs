use kerros::{Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ReadNotes {
    #[migration(via = From)]
    notes: Read<RkyvSpace<u32, String>>,
}

fn main() {}
