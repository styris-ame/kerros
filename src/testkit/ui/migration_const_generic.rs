use kerros::{Discard, Migration, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct DropNotes<const N: usize> {
    notes: Discard<RkyvSpace<u32, [u8; N]>>,
}

fn main() {}
