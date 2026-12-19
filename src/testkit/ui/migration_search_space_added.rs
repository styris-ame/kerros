use kerros::{Add, Build, Migration, SearchSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct AddSearch {
    search: Add<SearchSpace<u32>>,
}

impl Migration for AddSearch {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            search: Build::empty(),
        }
    }
}

fn main() {}
