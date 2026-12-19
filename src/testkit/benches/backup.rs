//! How fast each zstd level packs a store into a backup archive, and how small, for stores of structured records and of
//! text. `TESTKIT_CODEC_ROWS` sets how many rows each holds, 200,000 by default, and each is built once and isn't timed.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use divan::Bencher;
use kerros::testkit::codec::{Shape, build, directory_size, pack_store, pack_zstd};
use kerros::testkit::{TempStore, env_or};

const LEVELS: [i32; 6] = [1, 3, 6, 10, 14, 17];

/// Each shape's store, built the first time it's asked for, with its size as stored and as a plain tar
static STORES: LazyLock<Mutex<BTreeMap<&'static str, &'static (TempStore, u64)>>> = LazyLock::new(Mutex::default);

fn store(shape: Shape) -> &'static (TempStore, u64) {
    let name = match shape {
        Shape::Structured => "structured",
        Shape::Text => "text",
    };
    let mut stores = STORES.lock().expect("no build panicked");
    stores.entry(name).or_insert_with(|| {
        let store = TempStore::new().expect("a folder for the store");
        let logical = build(&store.path(), shape, env_or("TESTKIT_CODEC_ROWS", 200_000)).expect("the store builds");
        let tar = pack_store(&store.path()).expect("the store packs");
        let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
        println!(
            "{name}: {:.1} MiB of keys and values, {:.1} MiB stored with lz4, {:.1} MiB as a plain tar",
            mib(logical),
            mib(directory_size(&store.path())),
            mib(tar)
        );
        Box::leak(Box::new((store, tar)))
    })
}

fn pack(bencher: Bencher, shape: Shape, level: i32) {
    let (store, tar) = store(shape);
    let bytes = pack_zstd(&store.path(), level).expect("the store packs");
    println!("{shape:?} at zstd {level}: {:.1}% smaller than the plain tar", 100.0 * (1.0 - bytes as f64 / *tar as f64));
    bencher.bench(|| pack_zstd(&store.path(), level).expect("the store packs"));
}

#[divan::bench(args = LEVELS, sample_count = 3, sample_size = 1)]
fn structured(bencher: Bencher, level: i32) {
    pack(bencher, Shape::Structured, level);
}

#[divan::bench(args = LEVELS, sample_count = 3, sample_size = 1)]
fn text(bencher: Bencher, level: i32) {
    pack(bencher, Shape::Text, level);
}
