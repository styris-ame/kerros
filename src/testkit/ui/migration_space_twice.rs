use kerros::{Discard, Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct DropNotes {
    notes: Read<RkyvSpace<u32, String>>,
    #[migration(space = "contacts/notes")]
    old_notes: Discard<RkyvSpace<u32, String>>,
}

fn main() {}
