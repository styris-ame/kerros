use kerros::{Change, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ChangeNotes {
    notes: Change<RkyvSpace<u32, String>>,
}

fn main() {}
