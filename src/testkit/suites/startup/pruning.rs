//! 4.9: a store at every position against every list, full, locked and pruned. The oldest listed migration remembers
//! the ones pruned before it, a store that ran every pruned one runs the rest, one that didn't is refused, the newest is
//! always kept, and the locked copies have the identities the drafts ran under

use anyhow::Result;
use kerros::testkit::{CrashBody, CrashPoint, Identity, TempStore, assert_none, opening, take_trace};

use super::*;

/// A list a store is opened with
struct List {
    name: &'static str,
    open: CrashBody,
    /// The position its first migration comes after, which a store has to be at or past
    start: usize,
    /// The position it ends at
    end: usize,
}

const LISTS: [List; 11] = [
    List {
        name: "no migrations yet",
        open: opening::<R0>,
        start: 0,
        end: 0,
    },
    List {
        name: "the first release's",
        open: opening::<R1>,
        start: 0,
        end: 1,
    },
    List {
        name: "the second release's",
        open: opening::<R2>,
        start: 0,
        end: 2,
    },
    List {
        name: "the rename-only release's",
        open: opening::<R3>,
        start: 0,
        end: 3,
    },
    List {
        name: "the full list",
        open: opening::<R4>,
        start: 0,
        end: 4,
    },
    List {
        name: "the full list locked",
        open: opening::<L4>,
        start: 0,
        end: 4,
    },
    List {
        name: "one pruned",
        open: opening::<P1>,
        start: 1,
        end: 4,
    },
    List {
        name: "two pruned",
        open: opening::<P2>,
        start: 2,
        end: 4,
    },
    List {
        name: "all but the newest pruned",
        open: opening::<P3>,
        start: 3,
        end: 4,
    },
    List {
        name: "pruned to a draft",
        open: opening::<PrunedToADraft>,
        start: 2,
        end: 4,
    },
    List {
        name: "every one pruned",
        open: opening::<Unlisted>,
        start: 4,
        end: 4,
    },
];

const ROWS: u32 = 1_000;

/// What opening a store at `position` with `list` has to do: run it to the position the list ends at, or be refused
/// with the message
fn expected(list: &List, position: usize) -> std::result::Result<usize, String> {
    // A list runs from just past its start to its end, so one that lists nothing starts where it ends
    if list.start == list.end {
        return match position {
            0 if list.end == 0 => Ok(0),
            0 => Err(REFUSED_BY_ITS_SPACES.to_owned()),
            position => Err(unlisted(NAMES[position])),
        };
    }
    let first = NAMES[list.start + 1];
    match position {
        position if position > list.end => Err(disagrees(NAMES[position], first)),
        0 if list.start > 0 => Err(too_old(first)),
        position if position < list.start => Err(disagrees(NAMES[position], first)),
        _ => Ok(list.end),
    }
}

/// What [`expected`] gives for a store at 0 opened with no migrations but the spaces at the end of the history, which
/// the check against its spaces refuses
const REFUSED_BY_ITS_SPACES: &str = "refused by its spaces";

#[test]
fn a_store_at_every_position_against_every_list_runs_the_rest_or_is_refused_untouched() -> Result<()> {
    let templates: Vec<TempStore> = (0..=4).map(|position| store_at(position, ROWS)).collect::<Result<_>>()?;
    let mut ran = 0;
    let mut refusals = 0;
    for list in &LISTS {
        for (position, template) in templates.iter().enumerate() {
            let what = format!("a store at {position} against {}", list.name);
            let store = template.copy()?;
            match expected(list, position) {
                Err(message) if message == REFUSED_BY_ITS_SPACES => {
                    let refused = store.refused(|| (list.open)(&store))?;
                    assert!(refused.contains("`contacts/counts` is stored as"), "{what}: {refused}");
                    assert!(refused.contains("`contacts/labels` is stored but not declared"), "{what}: {refused}");
                    refusals += 1;
                }
                Err(message) => {
                    assert_refused(&store, list.open, &message).map_err(|error| error.context(what.clone()))?;
                    refusals += 1;
                }
                Ok(end) => {
                    let archives = store.archives()?;
                    take_trace();
                    (list.open)(&store)?;
                    let described = take_trace().iter().filter(|point| **point == CrashPoint::Described).count();
                    assert_eq!(described, end - position, "{what}: the migrations it runs");
                    let raw = store.raw()?;
                    assert_at(&raw, end, ROWS)?;
                    assert_eq!(last(&raw)?, last_at(end, end as u64), "{what}");
                    assert_none(&what, &raw.audit()?);
                    drop(raw);
                    let mut taken = archives.clone();
                    if end > position {
                        taken.push(archive(position as u64 + 1, 1));
                    }
                    assert_eq!(store.archives()?, taken, "{what}: one backup when anything is pending");
                    ran += 1;
                }
            }
        }
    }
    println!("{ran} opens ran, {refusals} were refused");
    Ok(())
}

#[test]
fn the_locked_copies_have_the_identities_the_drafts_ran_under() {
    assert_eq!(locked::WidenCounts::IDENTITY, identity(1).unwrap());
    assert_eq!(locked::SplitLabels::IDENTITY, identity(2).unwrap());
    assert_eq!(locked::RenameTags::IDENTITY, identity(3).unwrap());
    assert_eq!(locked::TopicShares::IDENTITY, identity(4).unwrap());
}

/// Pruned lists put a fresh store where the full list does, so a store created by any of them opens with all of them
#[test]
fn a_fresh_store_created_with_a_pruned_list_opens_with_every_list_that_ends_there() -> Result<()> {
    let ends: Vec<&List> = LISTS.iter().filter(|list| list.end == 4 && list.start < 4).collect();
    for creator in &ends {
        let store = TempStore::new()?;
        (creator.open)(&store)?;
        assert_eq!(last(&store.raw()?)?, last_at(4, 0), "created by {}", creator.name);
        for list in &ends {
            (list.open)(&store)?;
        }
        assert_eq!(store.archives()?, Vec::<String>::new(), "created by {}: nothing ever pending", creator.name);
        assert_none(creator.name, &store.audit()?);
    }
    Ok(())
}
