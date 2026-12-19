//! Writers on several threads at once lose no update and leave no transaction half done, across trees
//!
//! Each writer moves amounts between accounts in `shared`, logs each move in a tree of its own and counts it, retrying
//! what conflicts. Every snapshot a reader takes meanwhile balances to zero and counts exactly the moves it logs, and
//! the end holds exactly the moves that committed.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Result, ensure};
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::world::{Solo, dedicated};
use kerros::testkit::{Rng, TempStore, assert_none, env_or, seed};
use kerros::{Database, PersistMode, Readable, RkyvSpace, Slice, SpaceGroup, StoreSpace};

const ACCOUNTS: u32 = 8;

#[derive(SpaceGroup)]
struct Ledger {
    balances: RkyvSpace<u32, i64>,
    #[space(options = dedicated())]
    moves: StoreSpace<(u32, u32), Slice>,
    count: RkyvSpace<(), u64>,
}

type Store = Database<Solo<Ledger>>;

/// One move of `amount` from `from` to `to`, logged as the `seq`th of `writer`, in one transaction. False when it
/// conflicted and has to be tried again.
fn transfer(db: &Store, writer: u32, seq: u32, (from, to, amount): (u32, u32, i64)) -> Result<bool> {
    let ledger = &db.test;
    let mut tx = db.write_tx()?;
    let read = |value: Option<easy_rkyv::TrustedRkyvRef<'_, i64>>| {
        value.map_or(0, |value| value.deserialize_untrusted().expect("a balance reads"))
    };
    ledger.balances.update_fetch(&mut tx, from, |balance| Some(read(balance) - amount))?;
    ledger.balances.update_fetch(&mut tx, to, |balance| Some(read(balance) + amount))?;
    ledger.moves.insert(&mut tx, (writer, seq), Slice::from(amount.to_be_bytes().to_vec()))?;
    ledger.count.update_fetch(&mut tx, (), |count| {
        Some(count.map_or(0, |count| count.deserialize_untrusted().expect("the count reads")) + 1)
    })?;
    Ok(tx.commit()?.is_ok())
}

/// What one snapshot holds: the sum of every balance, the count, and how many moves are logged
fn totals(db: &Store, snapshot: &impl Readable) -> Result<(i64, u64, usize)> {
    let ledger = &db.test;
    let mut sum = 0;
    for balance in ledger.balances.iter_values(snapshot) {
        sum += balance?.deserialize_untrusted()?;
    }
    let count = ledger.count.get(snapshot, ())?.map(|count| count.deserialize_untrusted()).transpose()?.unwrap_or(0);
    Ok((sum, count, ledger.moves.len(snapshot)?))
}

fn run(writers: u32, moves: u32) -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Solo<Ledger>>()?;
    let done = AtomicBool::new(false);
    let (conflicts, snapshots) = (AtomicU64::new(0), AtomicU64::new(0));
    let problems: Vec<String> = std::thread::scope(|scope| {
        let reader = scope.spawn(|| -> Result<Vec<String>> {
            let mut problems = Vec::new();
            while !done.load(Ordering::Relaxed) {
                let (sum, count, logged) = totals(&db, &db.read_tx())?;
                snapshots.fetch_add(1, Ordering::Relaxed);
                if sum != 0 || count != logged as u64 {
                    problems.push(format!("a snapshot sums to {sum} and counts {count} moves, but logs {logged}"));
                }
            }
            Ok(problems)
        });
        let handles: Vec<_> = (0..writers)
            .map(|writer| {
                let (db, conflicts) = (&db, &conflicts);
                scope.spawn(move || -> Result<()> {
                    let mut rng = Rng::new(seed() ^ u64::from(writer));
                    for seq in 0..moves {
                        let from = rng.range(0..u64::from(ACCOUNTS), "from") as u32;
                        let to = rng.range(0..u64::from(ACCOUNTS), "to") as u32;
                        let amount = rng.range(1..1_000, "amount") as i64;
                        while !transfer(db, writer, seq, (from, to, amount))? {
                            conflicts.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Ok(())
                })
            })
            .collect();
        let mut problems = Vec::new();
        for handle in handles {
            if let Err(error) = handle.join().expect("a writer panicked") {
                problems.push(format!("a writer failed: {error:#}"));
            }
        }
        done.store(true, Ordering::Relaxed);
        match reader.join().expect("the reader panicked") {
            Ok(found) => problems.extend(found),
            Err(error) => problems.push(format!("the reader failed: {error:#}")),
        }
        problems
    });
    println!(
        "{} conflicts retried, {} snapshots checked",
        conflicts.load(Ordering::Relaxed),
        snapshots.load(Ordering::Relaxed)
    );
    assert_none("snapshots taken while writers ran", &problems);

    let total = u64::from(writers * moves);
    let check = |db: &Store| -> Result<()> {
        let (sum, count, logged) = totals(db, &kerros::NoTx)?;
        ensure!((sum, count, logged as u64) == (0, total, total), "the end sums to {sum}, counts {count}, logs {logged}");
        for writer in 0..writers {
            let seqs: Vec<u32> = db
                .test
                .moves
                .iter_keys_prefixed(&kerros::NoTx, (writer,))
                .map(|key| Ok(key?.get().1))
                .collect::<Result<_>>()?;
            ensure!(seqs == (0..moves).collect::<Vec<_>>(), "writer {writer} logged {} moves, each once", seqs.len());
        }
        Ok(())
    };
    check(&db)?;
    db.persist(PersistMode::SyncAll)?;
    drop(db);
    store.with::<Solo<Ledger>, _>(|db| check(db))?;
    assert_none("the audit", &store.audit()?);
    Ok(())
}

#[test]
fn writers_on_many_threads_lose_no_update_and_every_snapshot_is_whole() -> Result<()> {
    run(4, env_or("TESTKIT_MOVES", 150))
}

#[test]
#[ignore = "stress"]
fn stress_writers_on_many_threads_lose_no_update_and_every_snapshot_is_whole() -> Result<()> {
    run(12, env_or("TESTKIT_MOVES", 3_000))
}
