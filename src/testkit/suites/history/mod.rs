#![allow(dead_code, reason = "most migrations here are only declared, for the history check and the consts")]

/// Only `migrateable lock` writes real locks, so this stands in for one: `$name` is `$migration` locked after `$after`,
/// and runs as it does. Only the derive should implement `MigrationSpaces`, so this reaches past it.
macro_rules! locked {
    ($name:ident = $migration:ty, after = $after:expr) => {
        pub struct $name;

        impl kerros::__private::DerivedMigration for $name {}

        impl kerros::MigrationSpaces for $name {
            const DECLARATION: kerros::MigrationDecl = kerros::MigrationDecl {
                name: stringify!($name),
                path: concat!(module_path!(), "::", stringify!($name)),
                lock: kerros::Lock::Locked {
                    hash: <$migration as kerros::MigrationSpaces>::DECLARATION.hash,
                    after: $after,
                },
                ..<$migration as kerros::MigrationSpaces>::DECLARATION
            };
            type Old = <$migration as kerros::MigrationSpaces>::Old;
            type New<'a> = <$migration as kerros::MigrationSpaces>::New<'a>;
        }

        impl kerros::__private::MigrationTargets for $name {
            fn freeze(spaces: &kerros::__private::OldSpaces) -> Self::Old {
                <$migration as kerros::__private::MigrationTargets>::freeze(spaces)
            }

            fn targets<'a>(old: &'a Self::Old, new: Self::New<'a>) -> Vec<kerros::__private::Target<'a>> {
                <$migration as kerros::__private::MigrationTargets>::targets(old, new)
            }
        }

        impl kerros::Migration for $name {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                <$migration as kerros::Migration>::build(old)
            }
        }
    };
}

mod chain;
mod declarations;
mod replay;
mod states;

use std::panic::{AssertUnwindSafe, catch_unwind};

use kerros::__private::StageGroup;
use kerros::{GroupDecl, MigrationDecl, SpaceDecl, SpaceType};

/// A state as each space's full name and type as written, group by group, with derived spaces marked
pub fn render(state: &[GroupDecl]) -> Vec<String> {
    state.iter().flat_map(|group| group.spaces.iter().map(|space| render_space(group.name, space))).collect()
}

fn render_space(group: &str, space: &SpaceDecl) -> String {
    let derived = if space.derived {
        " (derived)"
    } else {
        ""
    };
    format!("{group}/{}: {}{derived}", space.name, space.type_text)
}

/// A state as each space's full name and type hash, group by group
pub fn hashes(state: &[GroupDecl]) -> Vec<(String, u128)> {
    state
        .iter()
        .flat_map(|group| group.spaces.iter().map(|space| (format!("{}/{}", group.name, space.name), space.hash)))
        .collect()
}

/// `S` named `name` in its group, as `#[derive(SpaceGroup)]` declares a space
pub fn space<S: SpaceType>(name: &'static str, type_text: &'static str) -> SpaceDecl {
    SpaceDecl {
        name,
        hash: S::HASH,
        derived: false,
        type_text,
    }
}

/// A group of `spaces`, as a schema's field declares it
pub fn group(name: &'static str, spaces: Vec<SpaceDecl>) -> GroupDecl {
    GroupDecl {
        name,
        spaces: spaces.leak(),
    }
}

/// The group `G` declares, under the field name `name`
pub fn declared<G: StageGroup>(name: &'static str) -> GroupDecl {
    GroupDecl {
        name,
        spaces: G::SPACES,
    }
}

/// Room for every space a test's history meets
const CAPACITY: usize = 64;

/// Why a history doesn't hold together: the index of the migration it's reported at, and the message
pub type Refusal = (usize, String);

/// Replays `migrations` back from the schema's `groups` with the very function `#[derive(Schema)]`'s `const` calls, at
/// run time, and gives every state from before the first migration to the schema's own, or the refusal
pub fn replay(groups: &[GroupDecl], migrations: &[MigrationDecl]) -> Result<Vec<Vec<GroupDecl>>, Refusal> {
    match migrations.len() {
        1 => replay_sized::<1>(groups, migrations),
        2 => replay_sized::<2>(groups, migrations),
        3 => replay_sized::<3>(groups, migrations),
        4 => replay_sized::<4>(groups, migrations),
        5 => replay_sized::<5>(groups, migrations),
        count => panic!("no test replays {count} migrations"),
    }
}

fn replay_sized<const M: usize>(groups: &[GroupDecl], migrations: &[MigrationDecl]) -> Result<Vec<Vec<GroupDecl>>, Refusal> {
    let history = kerros::__private::replay::<CAPACITY, M>(None, groups, migrations);
    if let Some(error) = history.error {
        let refused = catch_unwind(AssertUnwindSafe(|| error.fail())).expect_err("a refusal fails");
        let message = match (refused.downcast_ref::<String>(), refused.downcast_ref::<&str>()) {
            (Some(message), _) => message.clone(),
            (None, Some(message)) => (*message).to_owned(),
            (None, None) => panic!("a refusal fails with its message"),
        };
        return Err((error.at, message));
    }
    let mut states: Vec<Vec<GroupDecl>> = (0..M)
        .map(|state| {
            let spaces: &'static [SpaceDecl] = history.spaces::<CAPACITY>(state)[..history.space_count(state)].to_vec().leak();
            history.groups::<CAPACITY>(state, spaces)[..history.group_count(state)].to_vec()
        })
        .collect();
    states.push(groups.to_vec());
    Ok(states)
}
