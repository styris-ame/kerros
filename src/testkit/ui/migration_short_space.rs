use kerros::{Migration, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct ReadMessages {
    #[migration(space = "messages")]
    messages: Read<RkyvSpace<u32, String>>,
}

fn main() {}
