use kerros::{Discard, Migration, Read, RkyvSpace};

/// A raw identifier names the space its name without `r#` does
#[derive(Migration)]
#[migration(group = contacts)]
struct DropKinds {
    r#type: Read<RkyvSpace<u32, String>>,
    #[migration(space = "contacts/type")]
    kind: Discard<RkyvSpace<u32, String>>,
}

fn main() {}
