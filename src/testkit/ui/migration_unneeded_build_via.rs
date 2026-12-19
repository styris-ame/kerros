use kerros::{Change, Discard, Migration, RkyvSpace};

/// A `via` change and a discard build nothing of the app's, so the derive writes `build`
#[derive(Migration)]
#[migration(group = contacts)]
struct WidenCounts {
    #[migration(via = From)]
    counts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    notes: Discard<RkyvSpace<u32, String>>,
}

impl Migration for WidenCounts {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {}
}

fn main() {}
