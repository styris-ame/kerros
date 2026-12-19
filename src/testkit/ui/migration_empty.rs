use kerros::Migration;

#[derive(Migration)]
#[migration(group = contacts)]
struct Nothing {}

fn main() {}
