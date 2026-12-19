use kerros::prelude::*;
use kerros::{Frozen, OptimisticWriteTx, RkyvSpace};

fn clear(labels: &Frozen<RkyvSpace<u32, String>>, tx: &mut OptimisticWriteTx) {
    labels.remove(tx, 1);
}

fn main() {}
