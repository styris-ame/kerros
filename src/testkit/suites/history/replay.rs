//! The replay's op table, row by row, passing and failing: each history replayed at run time through the function the
//! derive's `const` check calls, with the state it gives or the exact message it refuses with
//!
//! The compile_fail suite shows the same refusals as compile errors.

use kerros::{
    Add, AliasSpace, Change, Discard, GroupDecl, Migration, MigrationDecl, MigrationSpaces, OpDecl, Read, Remove, Rename,
    RkyvSpace, SpaceDecl, SpaceType,
};

use super::{group, render, replay, space};

type Number = RkyvSpace<u32, u32>;
type Wide = RkyvSpace<u32, u64>;

const NUMBER: &str = "RkyvSpace<u32, u32>";
const WIDE: &str = "RkyvSpace<u32, u64>";

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReadNumbers {
    numbers: Read<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReadWide {
    numbers: Read<RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReadCounts {
    counts: Read<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct Widen {
    #[migration(via = From)]
    numbers: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct WidenAgain {
    #[migration(via = From)]
    numbers: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddNumbers {
    numbers: Add<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddWide {
    numbers: Add<RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RemoveNumbers {
    numbers: Remove<RkyvSpace<u32, u32>>,
    tally: Add<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DiscardNumbers {
    numbers: Discard<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DiscardCounts {
    counts: Discard<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameNumbers {
    #[migration(to = "counts")]
    numbers: Rename<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameCountsBack {
    #[migration(to = "numbers")]
    counts: Rename<RkyvSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ArchiveNumbers {
    #[migration(to = "archive/numbers")]
    numbers: Rename<RkyvSpace<u32, u32>>,
}

/// Builders written for a type another one only resembles: the same key and value under another sign, in another
/// kind of space, or a key's parts swapped
#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReadSigned {
    numbers: Read<RkyvSpace<u32, i32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReadAliases {
    numbers: Read<AliasSpace<u32, u32>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ReadPairs {
    pairs: Read<RkyvSpace<(u32, u64), bool>>,
}

/// Fields whose names aren't their spaces', declared in another order than their spaces sort in
#[derive(Migration)]
#[migration(group = contacts)]
pub struct Mixed {
    #[migration(via = From, space = "contacts/zeta")]
    first: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    #[migration(space = "contacts/alpha")]
    second: Read<RkyvSpace<u32, u32>>,
}

/// Declared like [`Widen`] under the same name, in another module
mod archive {
    use kerros::{Change, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct Widen {
        #[migration(via = From)]
        numbers: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }
}

const RENAMED: OpDecl = RenameNumbers::DECLARATION.ops[0];

/// Declarations the derive refuses, written by hand to reach the replay's own checks of them
const NAMES_TWICE: MigrationDecl = MigrationDecl {
    name: "NamesTwice",
    path: "NamesTwice",
    ops: &[DiscardNumbers::DECLARATION.ops[0], DiscardNumbers::DECLARATION.ops[0]],
    ..DiscardNumbers::DECLARATION
};

const RENAMED_TO_ITSELF: MigrationDecl = MigrationDecl {
    name: "RenamedToItself",
    path: "RenamedToItself",
    ops: &[OpDecl {
        to: Some("contacts/numbers"),
        ..RENAMED
    }],
    ..RenameNumbers::DECLARATION
};

const RENAMED_ONTO_A_FIELD: MigrationDecl = MigrationDecl {
    name: "RenamedOntoAField",
    path: "RenamedOntoAField",
    ops: &[DiscardCounts::DECLARATION.ops[0], RENAMED],
    ..RenameNumbers::DECLARATION
};

const RENAMED_TOGETHER: MigrationDecl = MigrationDecl {
    name: "RenamedTogether",
    path: "RenamedTogether",
    ops: &[
        RENAMED,
        OpDecl {
            field: "tallies",
            space: "contacts/tallies",
            ..RENAMED
        },
    ],
    ..RenameNumbers::DECLARATION
};

fn numbers() -> SpaceDecl {
    space::<Number>("numbers", NUMBER)
}

fn wide() -> SpaceDecl {
    space::<Wide>("numbers", WIDE)
}

fn counts() -> SpaceDecl {
    space::<Number>("counts", NUMBER)
}

fn derived(space: SpaceDecl) -> SpaceDecl {
    SpaceDecl {
        derived: true,
        ..space
    }
}

fn contacts(spaces: Vec<SpaceDecl>) -> Vec<GroupDecl> {
    vec![group("contacts", spaces)]
}

/// What a history should replay to: its states rendered, or the index and message it's refused with
type Expected = Result<Vec<Vec<&'static str>>, (usize, &'static str)>;

struct Row {
    what: &'static str,
    schema: Vec<GroupDecl>,
    migrations: Vec<MigrationDecl>,
    expected: Expected,
}

fn row(what: &'static str, schema: Vec<GroupDecl>, migrations: &[MigrationDecl], expected: Expected) -> Row {
    Row {
        what,
        schema,
        migrations: migrations.to_vec(),
        expected,
    }
}

const GONE: &str = "is there after it, but the schema doesn't declare it and no later migration removes it";
const DERIVED: &str = "is a derived space, which migrations can't name. Its derivation rebuilds it instead.";

fn rows() -> Vec<Row> {
    let (number, wide_number) = ("contacts/numbers: RkyvSpace<u32, u32>", "contacts/numbers: RkyvSpace<u32, u64>");
    let count = "contacts/counts: RkyvSpace<u32, u32>";
    let tally = space::<Number>("tally", NUMBER);
    let read = ReadNumbers::DECLARATION;
    let (widen, add, discard, rename) =
        (Widen::DECLARATION, AddNumbers::DECLARATION, DiscardNumbers::DECLARATION, RenameNumbers::DECLARATION);
    vec![
        // `Read`: present with its type after, and unchanged before
        row("a read", contacts(vec![numbers()]), &[read], Ok(vec![vec![number], vec![number]])),
        row(
            "a read of a space nothing declares",
            vec![],
            &[read],
            Err((0, leak(format!("migration `ReadNumbers`, field `numbers`: `contacts/numbers` {GONE}")))),
        ),
        row(
            "a read of another type than the schema's",
            contacts(vec![wide()]),
            &[read],
            Err((
                0,
                "migration `ReadNumbers`, field `numbers`: it leaves `contacts/numbers` as `RkyvSpace<u32, u32>`, but the \
                 schema declares it as `RkyvSpace<u32, u64>`",
            )),
        ),
        row(
            "a read of another type than a later migration changes",
            contacts(vec![wide()]),
            &[ReadWide::DECLARATION, widen],
            Err((
                1,
                "migration `Widen`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration `ReadWide` left \
                 `RkyvSpace<u32, u64>`",
            )),
        ),
        row(
            "a read of a space an earlier migration discarded, declared again since",
            contacts(vec![numbers()]),
            &[discard, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: it reads `contacts/numbers`, but migration `DiscardNumbers` \
                 discarded it before that",
            )),
        ),
        row(
            "a read of a space a later migration adds",
            contacts(vec![numbers()]),
            &[read, add],
            Err((
                1,
                "migration `AddNumbers` adds `contacts/numbers`, but it already exists at that point, since migration \
                 `ReadNumbers` leaves it there",
            )),
        ),
        row(
            "a read of a derived space",
            contacts(vec![derived(numbers())]),
            &[read],
            Err((0, leak(format!("migration `ReadNumbers`, field `numbers`: `contacts/numbers` {DERIVED}")))),
        ),
        // `Change`: its new type after, its old one before
        row("a change", contacts(vec![wide()]), &[widen], Ok(vec![vec![number], vec![wide_number]])),
        row(
            "a change to another type than the schema's",
            contacts(vec![numbers()]),
            &[widen],
            Err((
                0,
                "migration `Widen`, field `numbers`: it leaves `contacts/numbers` as `RkyvSpace<u32, u64>`, but the schema \
                 declares it as `RkyvSpace<u32, u32>`",
            )),
        ),
        row(
            "a change from another type than the migration before it left",
            contacts(vec![wide()]),
            &[widen, WidenAgain::DECLARATION],
            Err((
                1,
                "migration `WidenAgain`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration `Widen` \
                 left `RkyvSpace<u32, u64>`",
            )),
        ),
        row(
            "a change of a space nothing declares",
            vec![],
            &[widen],
            Err((0, leak(format!("migration `Widen`, field `numbers`: `contacts/numbers` {GONE}")))),
        ),
        row(
            "a change of a space an earlier migration discarded",
            contacts(vec![wide()]),
            &[discard, widen],
            Err((
                1,
                "migration `Widen`, field `numbers`: it changes `contacts/numbers`, but migration `DiscardNumbers` \
                 discarded it before that",
            )),
        ),
        row(
            "a change of a derived space",
            contacts(vec![derived(wide())]),
            &[widen],
            Err((0, leak(format!("migration `Widen`, field `numbers`: `contacts/numbers` {DERIVED}")))),
        ),
        // `Add`: there after, absent before
        row("an add", contacts(vec![numbers()]), &[add], Ok(vec![vec![], vec![number]])),
        row(
            "an add of another type than the schema's",
            contacts(vec![wide()]),
            &[add],
            Err((
                0,
                "migration `AddNumbers`, field `numbers`: it leaves `contacts/numbers` as `RkyvSpace<u32, u32>`, but the \
                 schema declares it as `RkyvSpace<u32, u64>`",
            )),
        ),
        row(
            "an add of a space nothing declares after",
            vec![],
            &[add],
            Err((0, leak(format!("migration `AddNumbers`, field `numbers`: `contacts/numbers` {GONE}")))),
        ),
        row(
            "an add of another type than a later migration reads",
            contacts(vec![numbers()]),
            &[AddWide::DECLARATION, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration `AddWide` \
                 left `RkyvSpace<u32, u64>`",
            )),
        ),
        row(
            "an add of a space an earlier migration left",
            contacts(vec![wide()]),
            &[widen, AddWide::DECLARATION],
            Err((
                1,
                "migration `AddWide` adds `contacts/numbers`, but it already exists at that point, since migration `Widen` \
                 leaves it there",
            )),
        ),
        row(
            "an add of a derived space",
            contacts(vec![derived(numbers())]),
            &[add],
            Err((0, leak(format!("migration `AddNumbers`, field `numbers`: `contacts/numbers` {DERIVED}")))),
        ),
        // `Remove` and `Discard`: absent after, or a new space under the name, and there before
        row("a discard", vec![], &[discard], Ok(vec![vec![number], vec![]])),
        row(
            "a discard of a name the schema declares again",
            contacts(vec![wide()]),
            &[discard],
            Ok(vec![vec![number], vec![wide_number]]),
        ),
        row(
            "a discard of a plain space whose name a derived space takes",
            contacts(vec![derived(numbers())]),
            &[discard],
            Ok(vec![vec![number], vec!["contacts/numbers: RkyvSpace<u32, u32> (derived)"]]),
        ),
        row(
            "a remove",
            contacts(vec![tally]),
            &[RemoveNumbers::DECLARATION],
            Ok(vec![vec![number], vec!["contacts/tally: RkyvSpace<u32, u32>"]]),
        ),
        row(
            "a remove of a space a later migration reads",
            contacts(vec![numbers(), tally]),
            &[RemoveNumbers::DECLARATION, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: it reads `contacts/numbers`, but migration `RemoveNumbers` \
                 removed it before that",
            )),
        ),
        row(
            "a discard of another type than the migration before it left",
            vec![],
            &[widen, discard],
            Err((
                1,
                "migration `DiscardNumbers`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration `Widen` \
                 left `RkyvSpace<u32, u64>`",
            )),
        ),
        // `Rename`: `to` there after and the old name gone or new, the old name there before and `to` absent
        row("a rename", contacts(vec![counts()]), &[rename], Ok(vec![vec![number], vec![count]])),
        row(
            "a rename whose old name the schema declares again",
            contacts(vec![counts(), wide()]),
            &[rename],
            Ok(vec![vec![number], vec![count, wide_number]]),
        ),
        row(
            "a rename onto another type than the schema's",
            contacts(vec![space::<Wide>("counts", WIDE)]),
            &[rename],
            Err((
                0,
                "migration `RenameNumbers`, field `numbers`: it leaves `contacts/counts` as `RkyvSpace<u32, u32>`, but the \
                 schema declares it as `RkyvSpace<u32, u64>`",
            )),
        ),
        row(
            "a rename onto a name nothing declares",
            contacts(vec![numbers()]),
            &[rename],
            Err((0, leak(format!("migration `RenameNumbers`, field `numbers`: `contacts/counts` {GONE}")))),
        ),
        row(
            "a rename onto a name an earlier migration read",
            contacts(vec![counts()]),
            &[ReadCounts::DECLARATION, rename],
            Err((
                1,
                "migration `RenameNumbers` renames `contacts/numbers` to `contacts/counts`, but it already exists at that \
                 point, since migration `ReadCounts` leaves it there",
            )),
        ),
        row(
            "a rename of a space a later migration reads by its old name",
            contacts(vec![counts(), numbers()]),
            &[rename, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: it reads `contacts/numbers`, but migration `RenameNumbers` \
                 renamed it before that",
            )),
        ),
        row(
            "a rename there and back",
            contacts(vec![numbers()]),
            &[rename, RenameCountsBack::DECLARATION],
            Ok(vec![vec![number], vec![count], vec![number]]),
        ),
        row(
            "a rename, then a new space under the old name",
            contacts(vec![counts(), numbers()]),
            &[rename, add],
            Ok(vec![vec![number], vec![count], vec![count, number]]),
        ),
        row(
            "a rename into another group",
            vec![group("archive", vec![numbers()])],
            &[ArchiveNumbers::DECLARATION],
            Ok(vec![vec![number], vec!["archive/numbers: RkyvSpace<u32, u32>"]]),
        ),
        row(
            "a rename onto a derived space",
            contacts(vec![derived(counts())]),
            &[rename],
            Err((0, leak(format!("migration `RenameNumbers`, field `numbers`: `contacts/counts` {DERIVED}")))),
        ),
        // Each space once per migration, each migration once per list
        row(
            "a space named twice",
            vec![],
            &[NAMES_TWICE],
            Err((0, "migration `NamesTwice` names `contacts/numbers` twice, in fields `numbers` and `numbers`")),
        ),
        row(
            "a rename to its own name",
            contacts(vec![numbers()]),
            &[RENAMED_TO_ITSELF],
            Err((0, "migration `RenamedToItself`, field `numbers`: it renames `contacts/numbers` to the name it has")),
        ),
        row(
            "a rename onto another field's space",
            contacts(vec![counts()]),
            &[RENAMED_ONTO_A_FIELD],
            Err((
                0,
                "migration `RenamedOntoAField`, field `numbers`: it renames `contacts/numbers` to `contacts/counts`, which \
                 field `counts` names too",
            )),
        ),
        row(
            "two renames onto one name",
            contacts(vec![counts()]),
            &[RENAMED_TOGETHER],
            Err((
                0,
                "migration `RenamedTogether`, field `numbers`: it renames `contacts/numbers` to `contacts/counts`, which \
                 field `tallies` names too",
            )),
        ),
        row(
            "a migration listed twice",
            vec![],
            &[discard, discard],
            Err((1, "`DiscardNumbers` is listed twice, but a migration runs once")),
        ),
        // A space gone for good is blamed on the earlier migration that took it away, not on the schema
        row(
            "a read of a space an earlier migration discarded, declared nowhere since",
            vec![],
            &[discard, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: it reads `contacts/numbers`, but migration `DiscardNumbers` \
                 discarded it before that",
            )),
        ),
        row(
            "a change of a space an earlier migration renamed away, declared nowhere since",
            contacts(vec![counts()]),
            &[rename, widen],
            Err((
                1,
                "migration `Widen`, field `numbers`: it changes `contacts/numbers`, but migration `RenameNumbers` renamed \
                 it before that",
            )),
        ),
        row(
            "a read of a space removed by a migration whose builder took it over",
            contacts(vec![space::<Number>("tally", NUMBER)]),
            &[RemoveNumbers::DECLARATION, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: it reads `contacts/numbers`, but migration `RemoveNumbers` \
                 removed it before that",
            )),
        ),
        row(
            "a read of a space discarded, then added again, but declared nowhere after",
            vec![],
            &[discard, add, read],
            Err((2, leak(format!("migration `ReadNumbers`, field `numbers`: `contacts/numbers` {GONE}")))),
        ),
        row(
            "a read of a name another space was renamed onto, declared nowhere after",
            vec![],
            &[RenameCountsBack::DECLARATION, read],
            Err((1, leak(format!("migration `ReadNumbers`, field `numbers`: `contacts/numbers` {GONE}")))),
        ),
        row(
            "a draft that adds a space a locked migration read, blamed on the draft",
            contacts(vec![numbers()]),
            &[locked(read), add],
            Err((
                1,
                "migration `AddNumbers` adds `contacts/numbers`, but it already exists at that point, since migration \
                 `ReadNumbers` leaves it there",
            )),
        ),
        row(
            "a draft that changes a type a locked migration read, blamed on the draft",
            contacts(vec![wide()]),
            &[locked(ReadWide::DECLARATION), widen],
            Err((
                1,
                "migration `Widen`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration `ReadWide` left \
                 `RkyvSpace<u32, u64>`",
            )),
        ),
        // A builder can't see a type it wasn't written for, however close
        row(
            "a read of a value of another sign",
            contacts(vec![numbers()]),
            &[ReadSigned::DECLARATION],
            Err((
                0,
                "migration `ReadSigned`, field `numbers`: it leaves `contacts/numbers` as `RkyvSpace<u32, i32>`, but the \
                 schema declares it as `RkyvSpace<u32, u32>`",
            )),
        ),
        row(
            "a read of the same key and value in another kind of space",
            contacts(vec![numbers()]),
            &[ReadAliases::DECLARATION],
            Err((
                0,
                "migration `ReadAliases`, field `numbers`: it leaves `contacts/numbers` as `AliasSpace<u32, u32>`, but the \
                 schema declares it as `RkyvSpace<u32, u32>`",
            )),
        ),
        row(
            "a read of a key with its parts swapped",
            contacts(vec![space::<RkyvSpace<(u64, u32), bool>>("pairs", "RkyvSpace<(u64, u32), bool>")]),
            &[ReadPairs::DECLARATION],
            Err((
                0,
                "migration `ReadPairs`, field `pairs`: it leaves `contacts/pairs` as `RkyvSpace<(u32, u64), bool>`, but \
                 the schema declares it as `RkyvSpace<(u64, u32), bool>`",
            )),
        ),
        row(
            "a type as another migration left it, only resembling it",
            contacts(vec![numbers()]),
            &[ReadSigned::DECLARATION, read],
            Err((
                1,
                "migration `ReadNumbers`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration \
                 `ReadSigned` left `RkyvSpace<u32, i32>`",
            )),
        ),
        // Every message names the field that's wrong and the migration it's in, unmistakably
        row(
            "a field named apart from its space, declared before one that sorts first",
            contacts(vec![numbers_named("alpha"), numbers_named("zeta")]),
            &[Mixed::DECLARATION],
            Err((
                0,
                "migration `Mixed`, field `first`: it leaves `contacts/zeta` as `RkyvSpace<u32, u64>`, but the schema \
                 declares it as `RkyvSpace<u32, u32>`",
            )),
        ),
        row(
            "two listed migrations of one name, told apart by path",
            contacts(vec![wide()]),
            &[widen, archive::Widen::DECLARATION],
            Err((
                1,
                leak(format!(
                    "migration `{module}::archive::Widen`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but \
                     migration `{module}::Widen` left `RkyvSpace<u32, u64>`",
                    module = module_path!()
                )),
            )),
        ),
        row(
            "a migration whose name is its own alone, named without its path",
            contacts(vec![wide()]),
            &[widen, WidenAgain::DECLARATION, archive::Widen::DECLARATION],
            Err((
                2,
                leak(format!(
                    "migration `{}::archive::Widen`, field `numbers`: its old type is `RkyvSpace<u32, u32>`, but migration \
                     `WidenAgain` left `RkyvSpace<u32, u64>`",
                    module_path!()
                )),
            )),
        ),
    ]
}

/// `migration` as the first migration ever written, locked
fn locked(migration: MigrationDecl) -> MigrationDecl {
    MigrationDecl {
        lock: kerros::Lock::Locked {
            hash: migration.hash,
            after: None,
        },
        ..migration
    }
}

fn numbers_named(name: &'static str) -> SpaceDecl {
    space::<Number>(name, NUMBER)
}

fn leak(text: String) -> &'static str {
    text.leak()
}

/// The hash a rendered type has, so a state shown right by name and text is right by hash too
fn hash_of(type_text: &str) -> u128 {
    match type_text {
        NUMBER => Number::HASH,
        WIDE => Wide::HASH,
        other => panic!("no test declares `{other}`"),
    }
}

#[test]
fn every_row_of_the_op_table_passes_or_fails_as_it_should() {
    let mut failures = Vec::new();
    for Row {
        what,
        schema,
        migrations,
        expected,
    } in rows()
    {
        let replayed = replay(&schema, &migrations);
        if let Ok(states) = &replayed {
            for space in states.iter().flatten().flat_map(|group| group.spaces) {
                assert_eq!(space.hash, hash_of(space.type_text), "{what}: `{}` has another type's hash", space.name);
            }
        }
        let replayed = replayed.map(|states| states.iter().map(|state| render(state)).collect::<Vec<_>>());
        let matches = match (&replayed, &expected) {
            (Ok(states), Ok(expected)) => states == expected,
            (Err((at, message)), Err((expected_at, expected_message))) => at == expected_at && message == expected_message,
            _ => false,
        };
        if !matches {
            failures.push(format!("{what}:\n  replayed {replayed:?}\n  expected {expected:?}"));
        }
    }
    kerros::testkit::assert_none("the op table", &failures);
}

/// A state is a list of groups, and a group appears only while it has spaces
#[test]
fn a_state_has_no_empty_groups() {
    let states = replay(&contacts(vec![numbers()]), &[AddNumbers::DECLARATION]).unwrap();
    assert!(states[0].is_empty(), "{:?}", states[0]);
    let states = replay(&[group("archive", vec![numbers()])], &[ArchiveNumbers::DECLARATION]).unwrap();
    let names: Vec<Vec<&str>> = states.iter().map(|state| state.iter().map(|group| group.name).collect()).collect();
    assert_eq!(names, [vec!["contacts"], vec!["archive"]]);
}
