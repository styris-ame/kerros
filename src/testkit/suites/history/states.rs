//! The states `#[derive(Schema)]` works out from its history, each checked against one worked out by hand
//!
//! Lists whose oldest locked migrations were pruned, groups renamed since, names declared again and spaces only a
//! `Discard` can drop included, and the compile-time check and `STATES` shown to be the same replay.

use kerros::{
    Add, Change, Discard, GroupDecl, HeldBlobSpace, LargeBlobSpace, Migration, MigrationSpaces, Read, Remove, Rename, RkyvSpace,
    Schema, SearchSpace, SpaceDecl, SpaceGroup, SpaceType, StoreSpace,
};

use super::{hashes, render};

type Number = RkyvSpace<u32, u32>;
type Wide = RkyvSpace<u32, u64>;
type Text = RkyvSpace<u32, String>;
type Flag = RkyvSpace<u32, bool>;
type Messages = StoreSpace<u32, kerros::Slice>;

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddRememberMe {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct SplitTags {
    labels: Remove<RkyvSpace<u32, String>>,
    tags: Add<RkyvSpace<u32, String>>,
}

impl Migration for SplitTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.labels.map(|_, label| Ok(label)),
        }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    notes: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    #[migration(space = "email/messages")]
    messages: Read<StoreSpace<u32, kerros::Slice>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, u64>,
    pub organizations: RkyvSpace<u32, String>,
    pub tags: RkyvSpace<u32, String>,
    /// Declared again after `DropNotes`, as a new space
    pub notes: RkyvSpace<u32, bool>,
}

#[derive(SpaceGroup)]
pub struct EmailSpaces {
    pub messages: StoreSpace<u32, kerros::Slice>,
}

#[derive(Schema)]
#[schema(migrations = [AddRememberMe, SplitTags, DropNotes, RenameOrgs])]
pub struct Spaces {
    pub contacts: ContactSpaces,
    pub email: EmailSpaces,
}

fn space<S: SpaceType>(name: &str) -> (String, u128) {
    (name.to_owned(), S::HASH)
}

#[test]
fn the_states_are_the_replay_from_the_schema_back() {
    let messages = space::<Messages>("email/messages");
    let states: Vec<_> = Spaces::STATES.iter().map(|state| hashes(state)).collect();
    assert_eq!(
        states,
        [
            vec![
                space::<Number>("contacts/contacts"),
                space::<Text>("contacts/notes"),
                space::<Text>("contacts/orgs"),
                space::<Text>("contacts/labels"),
                messages.clone(),
            ],
            // After `AddRememberMe`
            vec![
                space::<Wide>("contacts/contacts"),
                space::<Text>("contacts/notes"),
                space::<Text>("contacts/orgs"),
                space::<Text>("contacts/labels"),
                messages.clone(),
            ],
            // After `SplitTags`
            vec![
                space::<Wide>("contacts/contacts"),
                space::<Text>("contacts/tags"),
                space::<Text>("contacts/notes"),
                space::<Text>("contacts/orgs"),
                messages.clone(),
            ],
            // After `DropNotes`, which leaves the name to the new space the schema declares
            vec![
                space::<Wide>("contacts/contacts"),
                space::<Text>("contacts/tags"),
                space::<Flag>("contacts/notes"),
                space::<Text>("contacts/orgs"),
                messages.clone(),
            ],
            // After `RenameOrgs`: the schema's own
            vec![
                space::<Wide>("contacts/contacts"),
                space::<Text>("contacts/organizations"),
                space::<Text>("contacts/tags"),
                space::<Flag>("contacts/notes"),
                messages,
            ],
        ]
    );

    assert_eq!(
        Spaces::STATES[0][0].spaces[0],
        SpaceDecl {
            name: "contacts",
            hash: Number::HASH,
            derived: false,
            type_text: "RkyvSpace<u32, u32>",
        }
    );
    assert_eq!(
        Spaces::MIGRATIONS,
        [AddRememberMe::DECLARATION, SplitTags::DECLARATION, DropNotes::DECLARATION, RenameOrgs::DECLARATION]
    );
}

/// The derive's `const` check and `STATES` come from one call of the replay, so calling it again at run time gives
/// exactly `STATES`
#[test]
fn the_states_are_the_result_of_the_replay_the_check_runs() {
    let schema = Spaces::STATES.last().unwrap();
    let replayed = super::replay(schema, Spaces::MIGRATIONS).unwrap();
    let expected: Vec<&[GroupDecl]> = Spaces::STATES.to_vec();
    assert_eq!(replayed.iter().map(Vec::as_slice).collect::<Vec<_>>(), expected);
}

/// A history that doesn't compile, declared again here so it can be replayed at run time. The replay refuses it with
/// the very message the compile error has, and leaves every state before the refusal empty.
mod refused {
    use kerros::{Change, Migration, RkyvSpace, SpaceGroup};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct AddRememberMe {
        #[migration(via = From)]
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct ContactNames {
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, String>>,
    }

    #[derive(SpaceGroup)]
    pub struct ContactSpaces {
        contacts: RkyvSpace<u32, String>,
    }
}

#[test]
fn a_refused_history_fails_the_replay_with_the_compile_error() {
    let groups = [super::declared::<refused::ContactSpaces>("contacts")];
    let migrations = [refused::AddRememberMe::DECLARATION, refused::ContactNames::DECLARATION];
    let (at, message) = super::replay(&groups, &migrations).unwrap_err();
    assert_eq!(at, 1);
    let compile_error = include_str!("../../ui/history_type_after_migration.stderr");
    assert!(compile_error.contains(&format!("evaluation panicked: {message}\n")), "{message}\n{compile_error}");

    let history = kerros::__private::replay::<16, 2>(None, &groups, &migrations);
    assert_eq!(history.error.unwrap().at, 1);
    // Found going back over `AddRememberMe`, so the state before `ContactNames` was already worked out
    assert_eq!([history.space_count(0), history.space_count(1)], [0, 1], "the replay stops where it's refused");
}

/// What came before `SplitTags` when it was locked, long since pruned
const PRUNED: u128 = 0x5eed;

locked!(LockedSplitTags = SplitTags, after = Some(PRUNED));
locked!(LockedDropNotes = DropNotes, after = Some(LockedSplitTags::DECLARATION.identity(None)));

/// `AddRememberMe` was pruned, and the oldest listed migration's `after` remembers it
#[derive(Schema)]
#[schema(migrations = [LockedSplitTags, LockedDropNotes, RenameOrgs])]
pub struct Pruned {
    pub contacts: ContactSpaces,
    pub email: EmailSpaces,
}

locked!(LockedRenameOrgs = RenameOrgs, after = Some(LockedDropNotes::DECLARATION.identity(None)));

/// Only the newest migration is left
#[derive(Schema)]
#[schema(migrations = [LockedRenameOrgs])]
pub struct PrunedToOne {
    pub contacts: ContactSpaces,
    pub email: EmailSpaces,
}

#[test]
fn pruning_the_oldest_locked_migrations_keeps_the_rest_of_the_history() {
    assert_eq!(Pruned::STATES, &Spaces::STATES[1..]);
    assert_eq!(PrunedToOne::STATES, &Spaces::STATES[3..]);
}

/// A schema with no history has one state, its own
#[derive(Schema)]
pub struct Unmigrated {
    pub contacts: ContactSpaces,
    pub email: EmailSpaces,
}

#[test]
fn a_schema_without_migrations_has_only_its_own_state() {
    assert!(Unmigrated::MIGRATIONS.is_empty());
    assert_eq!(Unmigrated::STATES.len(), 1);
    assert_eq!(Unmigrated::STATES[0], Spaces::STATES.last().copied().unwrap());
}

/// `people` was the group's name when `WidenPeople` was written, and `MovePeople` renamed it to `contacts`, so the
/// older migration names a group the schema no longer has
mod renamed_group {
    use kerros::{Change, Migration, Rename, RkyvSpace, Schema, SpaceGroup};

    #[derive(Migration)]
    #[migration(group = people)]
    pub struct WidenPeople {
        #[migration(via = From)]
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    /// Every space of the group, moved one by one
    #[derive(Migration)]
    #[migration(group = people)]
    pub struct MovePeople {
        #[migration(to = "contacts/contacts")]
        contacts: Rename<RkyvSpace<u32, u64>>,
        #[migration(to = "contacts/notes")]
        notes: Rename<RkyvSpace<u32, String>>,
    }

    #[derive(SpaceGroup)]
    pub struct ContactSpaces {
        pub contacts: RkyvSpace<u32, u64>,
        pub notes: RkyvSpace<u32, String>,
    }

    #[derive(Schema)]
    #[schema(migrations = [WidenPeople, MovePeople])]
    pub struct Spaces {
        pub contacts: ContactSpaces,
    }
}

#[test]
fn a_migration_of_a_group_renamed_since_still_compiles() {
    let states: Vec<_> = renamed_group::Spaces::STATES.iter().map(|state| render(state)).collect();
    assert_eq!(
        states,
        [
            vec!["people/contacts: RkyvSpace<u32, u32>", "people/notes: RkyvSpace<u32, String>"],
            vec!["people/contacts: RkyvSpace<u32, u64>", "people/notes: RkyvSpace<u32, String>"],
            vec!["contacts/contacts: RkyvSpace<u32, u64>", "contacts/notes: RkyvSpace<u32, String>"],
        ]
    );
    let groups: Vec<Vec<&str>> =
        renamed_group::Spaces::STATES.iter().map(|state| state.iter().map(|group| group.name).collect()).collect();
    assert_eq!(groups, [vec!["people"], vec!["people"], vec!["contacts"]], "a group is there only while it has spaces");
}

/// A space moved out of the way and its name taken again, a whole group added, and pins folded into users across
/// groups
mod reshaped {
    use kerros::{Add, Build, Change, Migration, Remove, Rename, RkyvSpace, Schema, SpaceGroup, StoreSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct RenameOrgs {
        #[migration(to = "organizations")]
        orgs: Rename<RkyvSpace<u32, String>>,
    }

    #[derive(Migration)]
    #[migration(group = regions)]
    pub struct AddRegions {
        regions: Add<RkyvSpace<u8, String>>,
    }

    impl Migration for AddRegions {
        fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                regions: Build::empty(),
            }
        }
    }

    #[derive(Migration)]
    #[migration(group = users)]
    pub struct PinsIntoUsers {
        users: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
        #[migration(space = "contacts/pins")]
        pins: Remove<StoreSpace<(u32, u32), kerros::Slice>>,
    }

    impl Migration for PinsIntoUsers {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                users: old.users.map(|_, user| Ok(u64::from(user))).consuming(&old.pins),
            }
        }
    }

    #[derive(SpaceGroup)]
    pub struct UserSpaces {
        pub users: RkyvSpace<u32, u64>,
    }

    #[derive(SpaceGroup)]
    pub struct ContactSpaces {
        pub organizations: RkyvSpace<u32, String>,
        /// A new space under the name `RenameOrgs` moved away from
        pub orgs: RkyvSpace<u32, bool>,
    }

    #[derive(SpaceGroup)]
    pub struct RegionSpaces {
        pub regions: RkyvSpace<u8, String>,
    }

    #[derive(Schema)]
    #[schema(migrations = [RenameOrgs, AddRegions, PinsIntoUsers])]
    pub struct Spaces {
        pub users: UserSpaces,
        pub contacts: ContactSpaces,
        pub regions: RegionSpaces,
    }
}

#[test]
fn renamed_added_and_folded_spaces_show_in_each_state() {
    let states: Vec<_> = reshaped::Spaces::STATES.iter().map(|state| render(state)).collect();
    let pins = "contacts/pins: StoreSpace<(u32, u32), kerros::Slice>";
    assert_eq!(
        states,
        [
            vec!["users/users: RkyvSpace<u32, u32>", "contacts/orgs: RkyvSpace<u32, String>", pins],
            // After `RenameOrgs`, whose old name no later migration touches, so it's the new space the schema declares
            vec![
                "users/users: RkyvSpace<u32, u32>",
                "contacts/organizations: RkyvSpace<u32, String>",
                "contacts/orgs: RkyvSpace<u32, bool>",
                pins,
            ],
            // After `AddRegions`, the first space of its group
            vec![
                "users/users: RkyvSpace<u32, u32>",
                "contacts/organizations: RkyvSpace<u32, String>",
                "contacts/orgs: RkyvSpace<u32, bool>",
                pins,
                "regions/regions: RkyvSpace<u8, String>",
            ],
            // After `PinsIntoUsers`: the schema's own
            vec![
                "users/users: RkyvSpace<u32, u64>",
                "contacts/organizations: RkyvSpace<u32, String>",
                "contacts/orgs: RkyvSpace<u32, bool>",
                "regions/regions: RkyvSpace<u8, String>",
            ],
        ]
    );
}

/// A `Discard` of a blob or search space gives the builder nothing to read
#[derive(Migration)]
#[migration(group = files)]
pub struct DropFiles {
    attachments: Discard<LargeBlobSpace<u32>>,
    documents: Discard<HeldBlobSpace<u32, u32, u32>>,
    search: Discard<SearchSpace<[u8; 16]>>,
    names: Discard<RkyvSpace<u32, String>>,
}

/// Each composite space's frozen form is `()`, and a space of rows' still reads
fn frozen(old: &<DropFiles as MigrationSpaces>::Old) -> [&(); 3] {
    let _: &kerros::Frozen<RkyvSpace<u32, String>> = &old.names;
    [&old.attachments, &old.documents, &old.search]
}

#[derive(SpaceGroup)]
pub struct FileSpaces {
    pub kept: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropFiles])]
pub struct Files {
    pub files: FileSpaces,
}

#[test]
fn a_blob_or_search_space_is_discarded() {
    let states: Vec<_> = Files::STATES.iter().map(|state| render(state)).collect();
    assert_eq!(
        states,
        [
            vec![
                "files/kept: RkyvSpace<u32, String>",
                "files/attachments: LargeBlobSpace<u32>",
                "files/documents: HeldBlobSpace<u32, u32, u32>",
                "files/names: RkyvSpace<u32, String>",
                "files/search: SearchSpace<[u8; 16]>",
            ],
            vec!["files/kept: RkyvSpace<u32, String>"],
        ]
    );
    let before = Files::STATES[0][0].spaces;
    assert_eq!(before[1].hash, <LargeBlobSpace<u32> as SpaceType>::HASH);
    assert_eq!(before[2].hash, <HeldBlobSpace<u32, u32, u32> as SpaceType>::HASH);
    assert_eq!(before[4].hash, <SearchSpace<[u8; 16]> as SpaceType>::HASH);
}
