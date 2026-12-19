//! A seeded model of a store's releases, each declaring its derived spaces anew, and an app starting its rebuilds
//!
//! Every release adds, drops, retypes, moves and re-derives spaces at random, and sometimes a dedicated tree is lost or
//! the app dies before it starts what's owed. After each open, every derived space has to hold what its derivation
//! built, or be owed a rebuild the app will run, every `rebuild/` record has to name a derivation some declared space
//! waits for, and every space's rows have to be what the model says survived.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail, ensure};
use easy_rkyv::TrustedRkyvImpl;
use kerros::prelude::*;
use kerros::testkit::world::dedicated;
use kerros::testkit::{Rng, TempStore, env_or, seed};
use kerros::{Database, NoTx, OptimisticWriteTx, PersistMode, Placement, RkyvSpace, Slice, StoreSpace};

const NAMES: [&str; 4] = ["a", "b", "c", "d"];
const DERIVATIONS: [Option<&str>; 4] = [None, Some("IndexV1"), Some("IndexV2"), Some("CacheV1")];
const ROWS: u32 = 3;
const PLAIN: &str = "plain";

/// The three types a space is declared as, each with a hash of its own
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Narrow,
    Wide,
    Text,
}

const KINDS: [Kind; 3] = [Kind::Narrow, Kind::Wide, Kind::Text];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Decl {
    kind: Kind,
    own: bool,
    derived_by: Option<&'static str>,
}

/// What a space holds, as the model has it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Content {
    Empty,
    Plain,
    Built(&'static str),
}

enum Space {
    Narrow(StoreSpace<u32, Slice>),
    Wide(StoreSpace<u64, Slice>),
    Text(RkyvSpace<u32, String>),
}

impl Space {
    fn stage(group: &mut kerros::__private::SpaceGroup, name: &str, decl: Decl) -> Result<Self> {
        let placement = match decl.own {
            true => Placement::Dedicated(dedicated()),
            false => Placement::Shared,
        };
        Ok(match decl.kind {
            Kind::Narrow => Self::Narrow(group.stage(name, placement, decl.derived_by)?),
            Kind::Wide => Self::Wide(group.stage(name, placement, decl.derived_by)?),
            Kind::Text => Self::Text(group.stage(name, placement, decl.derived_by)?),
        })
    }

    /// Fills it with `marker` in every row, as a rebuild or the app's own writes would
    fn write(&self, tx: &mut OptimisticWriteTx, marker: &str) -> Result<()> {
        for key in 0..ROWS {
            match self {
                Self::Narrow(space) => space.insert(tx, key, Slice::from(marker.as_bytes()))?,
                Self::Wide(space) => space.insert(tx, u64::from(key), Slice::from(marker.as_bytes()))?,
                Self::Text(space) => space.insert(tx, key, marker.to_owned())?,
            }
        }
        Ok(())
    }

    /// The marker every row holds, or `None` when it holds none
    fn marker(&self) -> Result<Option<String>> {
        let markers: Vec<String> = match self {
            Self::Narrow(space) => {
                space.iter_values(&NoTx).map(|value| Ok(String::from_utf8(value?.to_vec())?)).collect::<Result<_>>()?
            }
            Self::Wide(space) => {
                space.iter_values(&NoTx).map(|value| Ok(String::from_utf8(value?.to_vec())?)).collect::<Result<_>>()?
            }
            Self::Text(space) => space.iter_values(&NoTx).map(|value| value?.deserialize_untrusted()).collect::<Result<_>>()?,
        };
        match markers.first() {
            None => Ok(None),
            Some(first) => {
                ensure!(markers.len() == ROWS as usize && markers.iter().all(|marker| marker == first), "torn rows {markers:?}");
                Ok(Some(first.clone()))
            }
        }
    }
}

type Schema = BTreeMap<&'static str, Decl>;
type Opened = Database<Vec<(&'static str, Space)>>;

fn open(store: &TempStore, schema: &Schema) -> Result<Opened> {
    store.open_staged(|init| {
        let mut group = init.group("test");
        schema.iter().map(|(name, decl)| Ok((*name, Space::stage(&mut group, name, *decl)?))).collect()
    })
}

/// Whether opening a store of `old` as `new` is refused: a plain space dropped, or declared plain as another type
fn refused(old: &Schema, new: &Schema) -> bool {
    old.iter().any(|(name, old)| match new.get(name) {
        None => old.derived_by.is_none(),
        Some(new) => new.kind != old.kind && new.derived_by.is_none(),
    })
}

fn decl(rng: &mut Rng) -> Decl {
    Decl {
        kind: *rng.pick(&KINDS, "kind"),
        own: rng.chance(30, "in a tree of its own"),
        derived_by: *rng.pick(&DERIVATIONS, "derived by"),
    }
}

/// A release after `schema`, changing one or two spaces
fn release(schema: &Schema, rng: &mut Rng) -> Schema {
    let mut next = schema.clone();
    for _ in 0..rng.range(1..=2, "changes") {
        let name = *rng.pick(&NAMES, "space");
        let Some(current) = next.get(name).copied() else {
            next.insert(name, decl(rng));
            continue;
        };
        match rng.below(4, "change") {
            0 => drop(next.remove(name)),
            1 => drop(next.insert(
                name,
                Decl {
                    kind: *rng.pick(&KINDS, "kind"),
                    ..current
                },
            )),
            2 => drop(next.insert(
                name,
                Decl {
                    derived_by: *rng.pick(&DERIVATIONS, "derived by"),
                    ..current
                },
            )),
            _ => drop(next.insert(
                name,
                Decl {
                    own: !current.own,
                    ..current
                },
            )),
        }
    }
    next
}

struct Model {
    schema: Schema,
    content: BTreeMap<&'static str, Content>,
    /// The derivations the app keeps a fingerprint of: the ones it registered when it last started its rebuilds, as
    /// this app's registry forgets one it no longer registers
    fingerprinted: BTreeSet<&'static str>,
}

/// Counts of what the run did, printed at the end so a run that never reached a case shows
#[derive(Debug, Default)]
struct Seen {
    opens: usize,
    refused: usize,
    trees_lost: usize,
    app_died: usize,
    rebuilds_run: usize,
    owed_after_open: usize,
}

fn check(db: &Opened, model: &Model, expected: &BTreeMap<&'static str, Content>) -> Result<Vec<String>> {
    let pending = db.pending_rebuilds()?;
    let waited_for: BTreeSet<&str> = model.schema.values().filter_map(|decl| decl.derived_by).collect();
    let mut problems = Vec::new();
    for derivation in &pending {
        if !waited_for.contains(derivation.as_str()) {
            problems
                .push(format!("`rebuild/{derivation}` is owed, but no declared space waits for it, so nothing would clear it"));
        }
    }
    for (name, space) in db.iter() {
        let expected = expected[name];
        let found = match space.marker()?.as_deref() {
            None => Content::Empty,
            Some(PLAIN) => Content::Plain,
            Some(marker) => match DERIVATIONS.iter().flatten().find(|derivation| **derivation == marker) {
                Some(derivation) => Content::Built(derivation),
                None => bail!("`{name}` holds rows marked `{marker}`"),
            },
        };
        if found != expected {
            problems.push(format!("`{name}` holds {found:?}, but {expected:?} should have survived the open"));
        }
        let decl = model.schema[name];
        if let Some(derivation) = decl.derived_by {
            let rebuilt = pending.iter().any(|owed| owed == derivation) || !model.fingerprinted.contains(derivation);
            if found != Content::Built(derivation) && !rebuilt {
                problems.push(format!(
                    "`{name}` holds {found:?}, not what {derivation} builds, and nothing is queued to rebuild it, nor is its \
                     fingerprint new"
                ));
            }
        }
    }
    Ok(problems)
}

/// Starts every rebuild owed, and those of the derivations whose fingerprint the app doesn't have, in one transaction
/// that also writes what they build, as the app's rebuild registry does
fn start_rebuilds(db: &Opened, model: &mut Model, seen: &mut Seen) -> Result<()> {
    let owed = db.pending_rebuilds()?;
    let registered: BTreeSet<&'static str> = model.schema.values().filter_map(|decl| decl.derived_by).collect();
    let run: BTreeSet<&'static str> = registered
        .iter()
        .copied()
        .filter(|derivation| owed.iter().any(|owed| owed == derivation) || !model.fingerprinted.contains(derivation))
        .collect();
    let mut tx = db.write_tx()?;
    for derivation in &owed {
        db.clear_pending_rebuild(&mut tx, derivation);
    }
    for (name, space) in db.iter() {
        if let Some(derivation) = model.schema[name].derived_by.filter(|derivation| run.contains(derivation)) {
            space.write(&mut tx, derivation)?;
            model.content.insert(name, Content::Built(derivation));
        }
    }
    tx.commit()??;
    db.persist(PersistMode::SyncAll)?;
    seen.rebuilds_run += run.len();
    model.fingerprinted = registered;
    Ok(())
}

/// The app's own writes into some of its plain spaces
fn write_plain(db: &Opened, model: &mut Model, rng: &mut Rng) -> Result<()> {
    let mut tx = db.write_tx()?;
    for (name, space) in db.iter() {
        if model.schema[name].derived_by.is_none() && rng.chance(60, "plain space written") {
            space.write(&mut tx, PLAIN)?;
            model.content.insert(name, Content::Plain);
        }
    }
    tx.commit()??;
    Ok(db.persist(PersistMode::SyncAll)?)
}

/// Loses the tree of one derived space in a tree of its own, as a mistaken cleanup might
fn lose_a_tree(store: &TempStore, model: &Model, rng: &mut Rng) -> Result<Option<&'static str>> {
    let candidates: Vec<&'static str> =
        model.schema.iter().filter(|(_, decl)| decl.own && decl.derived_by.is_some()).map(|(name, _)| *name).collect();
    if candidates.is_empty() || !rng.chance(15, "a derived tree is lost") {
        return Ok(None);
    }
    let name = *rng.pick(&candidates, "whose tree");
    let raw = store.raw()?;
    let tree = raw.meta()?.spaces[&format!("test/{name}")].tree.clone();
    raw.delete_keyspace(&tree)?;
    Ok(Some(name))
}

fn run(seed: u64, steps: usize) -> Result<Seen> {
    let mut rng = Rng::new(seed);
    let store = TempStore::new()?;
    let mut model = Model {
        schema: Schema::new(),
        content: BTreeMap::new(),
        fingerprinted: BTreeSet::new(),
    };
    let mut seen = Seen::default();
    let mut restart = false;
    for step in 0..steps {
        rng.step(format!("release {step}"));
        let next = match restart {
            true => model.schema.clone(),
            false => release(&model.schema, &mut rng),
        };
        if refused(&model.schema, &next) {
            rng.step(format!("opening {next:?}, which is refused"));
            store
                .refused(|| open(&store, &next).map(drop))
                .map_err(|error| anyhow::anyhow!(rng.report(format!("{error:#}"))))?;
            seen.refused += 1;
            continue;
        }
        let lost = match restart {
            true => None,
            false => lose_a_tree(&store, &model, &mut rng)?,
        };
        if lost.is_some() {
            seen.trees_lost += 1;
        }
        rng.step(format!("opening {next:?}, with the tree of {lost:?} lost"));
        let expected: BTreeMap<&'static str, Content> = next
            .iter()
            .map(|(name, new)| {
                let survived = match model.schema.get(name) {
                    Some(old) if old.kind == new.kind && lost != Some(*name) => model.content[name],
                    _ => Content::Empty,
                };
                (*name, survived)
            })
            .collect();
        let db = open(&store, &next).map_err(|error| anyhow::anyhow!(rng.report(format!("{error:#}"))))?;
        seen.opens += 1;
        model.schema = next;
        model.content = expected.clone();
        let problems = check(&db, &model, &expected)?;
        if !problems.is_empty() {
            bail!(rng.report(problems.join("\n")));
        }
        if !db.pending_rebuilds()?.is_empty() {
            seen.owed_after_open += 1;
        }
        restart = !restart && rng.chance(20, "the app dies before it starts its rebuilds");
        if restart {
            seen.app_died += 1;
            continue;
        }
        start_rebuilds(&db, &mut model, &mut seen)?;
        write_plain(&db, &mut model, &mut rng)?;
        drop(db);
        let problems = store.audit()?;
        if !problems.is_empty() {
            bail!(rng.report(format!("the audit found:\n{}", problems.join("\n"))));
        }
    }
    Ok(seen)
}

#[test]
fn no_release_leaves_a_derived_space_unbuilt_with_nothing_queued_or_a_record_nothing_clears() -> Result<()> {
    let runs: u64 = env_or("TESTKIT_DERIVED_RUNS", 4);
    for offset in 0..runs {
        let seen = run(seed().wrapping_add(offset), env_or("TESTKIT_DERIVED_STEPS", 120))?;
        println!("seed {}: {seen:?}", seed().wrapping_add(offset));
        assert!(seen.refused > 0 && seen.rebuilds_run > 0 && seen.owed_after_open > 0, "the run reached every case: {seen:?}");
    }
    Ok(())
}

#[test]
#[ignore = "stress"]
fn stress_no_release_leaves_a_derived_space_unbuilt_with_nothing_queued_or_a_record_nothing_clears() -> Result<()> {
    for offset in 0..env_or("TESTKIT_DERIVED_RUNS", 40u64) {
        let seen = run(seed().wrapping_add(offset), env_or("TESTKIT_DERIVED_STEPS", 400))?;
        println!("seed {}: {seen:?}", seed().wrapping_add(offset));
    }
    Ok(())
}
