use kerros::{Migration, Read};

#[derive(Migration)]
#[migration(group = contacts)]
struct ReadNotes<S: kerros::BuildSpace> {
    notes: Read<S>,
}

fn main() {}
