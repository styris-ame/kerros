use kerros::{RkyvSpace, SpaceGroup};

/// The view, where its predicate never holds
#[derive(SpaceGroup)]
#[spaces(view(any()))]
pub struct ContactSpaces {
    names: RkyvSpace<u32, String>,
}

fn names(spaces: &ContactSpaces) -> &RkyvSpace<u32, String> {
    spaces.spaces().names
}

fn main() {}
