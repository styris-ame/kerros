use kerros::prelude::*;
use kerros::{Add, Migration, MigrationSpaces, OptimisticWriteTx, Read, RkyvSpace};

#[derive(Migration)]
#[migration(group = contacts)]
struct CountLabels {
    labels: Read<RkyvSpace<u32, String>>,
    counts: Add<RkyvSpace<u32, u64>>,
}

/// A builder's spaces are frozen, so nothing writes through them
fn relabel(old: &<CountLabels as MigrationSpaces>::Old, tx: &mut OptimisticWriteTx) {
    old.labels.insert(tx, 1, &"relabelled".to_owned());
}

impl Migration for CountLabels {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            counts: old.labels.map(|_, label| Ok(label.len() as u64)),
        }
    }
}

fn main() {}
