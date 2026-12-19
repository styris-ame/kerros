//! Crash recovery, checked against the same store opened with no crash. Every attempt starts from a copy of one store,
//! closed at the migration before. After each crash or failed open the store has to be exactly that store, or exactly
//! the store the migration leaves, never anything between, and once an open succeeds it has to hold, byte for byte, what
//! the open with no crash left.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};

use super::crash::CrashBody;
use super::store::{Entry, Last, Raw, Rows, TempStore};
use crate::crash::CrashPoint;

/// What a store holds as its spaces: its last migration, each space's entry and rows, and the next id it hands out
#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub last: Option<Last>,
    pub entries: BTreeMap<String, Entry>,
    /// Each space's rows by its full name, keys without its id
    pub rows: BTreeMap<String, Rows>,
    pub next_space_id: Option<u32>,
}

impl Snapshot {
    pub fn of(raw: &Raw) -> Result<Self> {
        let meta = raw.meta()?;
        let rows = meta.spaces.keys().map(|name| Ok((name.clone(), raw.space_rows(name)?))).collect::<Result<_>>()?;
        Ok(Self {
            last: meta.last_migration,
            entries: meta.spaces,
            rows,
            next_space_id: meta.next_space_id,
        })
    }
}

/// One attempt at an open
#[derive(Clone, Copy)]
pub enum Attempt {
    /// A crash child running the body, which dies at the point's hit
    Crash(CrashBody, CrashPoint, u64),
    /// An open in this process, which has to fail
    Fail(CrashBody),
}

/// Where an attempt left the store
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Exactly at the migration before
    Before,
    /// Exactly where the migration leaves it, though what it replaced may not be freed yet
    After,
}

/// A store at the migration before, and the same store once `migrate` opened it with no crash
pub struct Recovery {
    template: TempStore,
    before: Snapshot,
    after: Snapshot,
    /// The store the open with no crash left, closed, and its keyspaces settled
    clean: TempStore,
    settled: BTreeMap<String, Rows>,
    /// Every point the open with no crash reached, in order
    trace: Vec<CrashPoint>,
    migrate: CrashBody,
}

impl Recovery {
    /// Opens a copy of `template`, a closed store, with `migrate` and no crash, as the open every attempt is held to
    pub fn new(template: TempStore, migrate: CrashBody) -> Result<Self> {
        let before = Snapshot::of(&template.raw()?)?;
        let clean = template.copy()?;
        super::crash::take_trace();
        migrate(&clean).context("Opening the store with no crash")?;
        let trace = super::crash::take_trace();
        let after = Snapshot::of(&clean.raw()?)?;
        ensure!(after.last != before.last, "Opening the store with no crash ran no migration");
        Ok(Self {
            before,
            after,
            settled: settled(&clean)?,
            clean,
            trace,
            template,
            migrate,
        })
    }

    /// The store as the open with no crash left it
    pub fn after(&self) -> &Snapshot {
        &self.after
    }

    /// The store before
    pub fn before(&self) -> &Snapshot {
        &self.before
    }

    /// The store the open with no crash left, closed
    pub fn clean(&self) -> &TempStore {
        &self.clean
    }

    /// Each point the open with no crash reached, with how often, in the order it first reached them
    pub fn reached(&self) -> Vec<(CrashPoint, u64)> {
        let mut reached: Vec<(CrashPoint, u64)> = Vec::new();
        for point in &self.trace {
            match reached.iter_mut().find(|(seen, _)| seen == point) {
                Some((_, hits)) => *hits += 1,
                None => reached.push((*point, 1)),
            }
        }
        reached
    }

    /// Every point and hit worth crashing at: each point the open with no crash reached, at its first hit, and for a
    /// point reached more often its second, a middle one and its last
    pub fn crash_points(&self) -> Vec<(CrashPoint, u64)> {
        let mut points = Vec::new();
        for (point, hits) in self.reached() {
            let picked: BTreeSet<u64> = [1, 2, hits.div_ceil(2) + 1, hits].into_iter().filter(|hit| *hit <= hits).collect();
            points.extend(picked.into_iter().map(|hit| (point, hit)));
        }
        points
    }

    /// Runs `attempts` one after another on a copy of the store, checking where each left it, then opens it with
    /// `migrate` and checks it holds what the open with no crash left, and that the audit finds nothing. Returns where
    /// each attempt left the store, and the store.
    pub fn attempt(&self, attempts: &[Attempt]) -> Result<(Vec<Side>, TempStore)> {
        let store = self.store()?;
        let mut sides = Vec::new();
        for (number, attempt) in attempts.iter().enumerate() {
            let what = match *attempt {
                Attempt::Crash(body, point, hit) => {
                    store.crash(body, point, hit)?;
                    format!("the crash at {point:?} (hit {hit})")
                }
                Attempt::Fail(body) => {
                    let Err(error) = body(&store) else {
                        bail!("attempt {}: the open that should fail succeeded", number + 1);
                    };
                    format!("the failed open (`{error:#}`)")
                }
            };
            let side = self.side(&store).with_context(|| format!("attempt {}, {what}", number + 1))?;
            sides.push(side);
        }
        self.finish(&store)?;
        Ok((sides, store))
    }

    /// A copy of the store before, for a test to run attempts on by hand
    pub fn store(&self) -> Result<TempStore> {
        self.template.copy()
    }

    /// Opens `store`, a copy of the store before that attempts ran on, with `migrate`, and checks it holds what the open
    /// with no crash left, and that the audit finds nothing
    pub fn finish(&self, store: &TempStore) -> Result<()> {
        (self.migrate)(store).context("The open after the attempts")?;
        let problems = differences(&self.settled, &settled(store)?);
        super::assert_none("the store against the one opened with no crash", &problems);
        super::assert_none("the audit", &store.audit()?);
        Ok(())
    }

    /// Where the closed `store` stands: exactly at the migration before, with whatever a migration that didn't commit
    /// reserved still to throw away, or exactly where the migration leaves it
    pub fn side(&self, store: &TempStore) -> Result<Side> {
        let raw = store.raw()?;
        let now = Snapshot::of(&raw)?;
        if now.last == self.before.last {
            ensure!(now.entries == self.before.entries, "the store is at the migration before, but its entries changed");
            let changed: Vec<&String> =
                now.rows.keys().filter(|name| now.rows.get(*name) != self.before.rows.get(*name)).collect();
            ensure!(changed.is_empty(), "the store is at the migration before, but {changed:?} changed");
            if let Some((_, ids)) = raw.meta()?.in_progress {
                let first = self.before.next_space_id.unwrap_or(0);
                let used: BTreeSet<u16> = now.entries.values().map(|entry| entry.id).collect();
                let wrong: Vec<u16> =
                    ids.iter().map(|(id, _)| *id).filter(|id| u32::from(*id) < first || used.contains(id)).collect();
                ensure!(wrong.is_empty(), "the migration in progress reserved {wrong:?}, which were handed out before");
            }
            return Ok(Side::Before);
        }
        ensure!(
            now.last == self.after.last,
            "the store's last migration is {:?}, neither the one before, {:?}, nor the migration, {:?}",
            now.last,
            self.before.last,
            self.after.last
        );
        ensure!(raw.meta()?.in_progress.is_none(), "the migration committed, but is still recorded as in progress");
        let names = |snapshot: &Snapshot| snapshot.rows.keys().cloned().collect::<Vec<_>>();
        ensure!(names(&now) == names(&self.after), "the migration committed, but the store has {:?}", names(&now));
        let changed: Vec<&String> = now.rows.keys().filter(|name| now.rows.get(*name) != self.after.rows.get(*name)).collect();
        ensure!(changed.is_empty(), "the migration committed, but {changed:?} differ from the open with no crash");
        Ok(Side::After)
    }
}

/// Every keyspace of the closed `store` with its rows, the last migration shown without when it ran, which is all that
/// tells two stores apart that went through the same opens
pub fn settled(store: &TempStore) -> Result<BTreeMap<String, Rows>> {
    let mut dump = store.dump()?;
    let last = store.raw()?.meta()?.last_migration;
    if let Some(meta) = dump.get_mut("meta") {
        for (_, value) in meta.iter_mut().filter(|(key, _)| key == b"last_migration") {
            *value = format!("{last:?}").into_bytes();
        }
    }
    Ok(dump)
}

/// Every way the keyspaces `actual` differ from `expected`: a keyspace missing or extra, and each row missing, extra or
/// holding another value, a few per keyspace
pub fn differences(expected: &BTreeMap<String, Rows>, actual: &BTreeMap<String, Rows>) -> Vec<String> {
    let mut problems = Vec::new();
    for name in expected.keys().chain(actual.keys()).collect::<BTreeSet<_>>() {
        let (Some(wanted), Some(got)) = (expected.get(name), actual.get(name)) else {
            let has = if actual.contains_key(name) {
                "has"
            } else {
                "lacks"
            };
            problems.push(format!("the store {has} the keyspace `{name}`"));
            continue;
        };
        let wanted: BTreeMap<&Vec<u8>, &Vec<u8>> = wanted.iter().map(|(key, value)| (key, value)).collect();
        let got: BTreeMap<&Vec<u8>, &Vec<u8>> = got.iter().map(|(key, value)| (key, value)).collect();
        let keys: BTreeSet<&&Vec<u8>> = wanted.keys().chain(got.keys()).collect();
        let differing: Vec<String> = keys
            .into_iter()
            .filter(|key| wanted.get(*key) != got.get(*key))
            .map(|key| {
                let shown = match name.as_str() {
                    "meta" => String::from_utf8_lossy(key).into_owned(),
                    _ => hex::encode(key),
                };
                match (wanted.get(key), got.get(key)) {
                    (Some(_), None) => format!("{shown} is missing"),
                    (None, Some(_)) => format!("{shown} shouldn't be there"),
                    _ => format!("{shown} holds another value"),
                }
            })
            .collect();
        if !differing.is_empty() {
            let shown: Vec<&String> = differing.iter().take(5).collect();
            problems.push(format!("`{name}` differs at {} keys: {shown:?}", differing.len()));
        }
    }
    problems
}
