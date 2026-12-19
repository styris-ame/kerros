use kerros::{Discard, Migration, RkyvSpace};

#[derive(Migration)]
struct DropNotes {
    #[migration(space = "contacts/drafts")]
    drafts: Discard<RkyvSpace<u32, String>>,
    notes: Discard<RkyvSpace<u32, String>>,
}

fn main() {}
