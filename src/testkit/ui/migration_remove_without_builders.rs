use kerros::{Change, Migration, Remove, RkyvSpace};

#[derive(Migration)]
#[migration(group = users)]
struct PinsIntoUsers {
    #[migration(via = From)]
    users: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    #[migration(space = "contacts/pins")]
    pins: Remove<RkyvSpace<u32, bool>>,
}

fn main() {}
