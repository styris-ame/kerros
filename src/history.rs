//! The history check `#[derive(Schema)]` runs at compile time: each migration listed once, the chain of the locked
//! ones, then every migration replayed backwards from the schema, which also gives the spaces at each point of the
//! history. It's all `const`, so it works on arrays sized by [`capacity`], and keeps the work per op to one pass over
//! the names, compared by hash, so a schema of hundreds of spaces still checks in moments.
#![allow(clippy::result_large_err, reason = "only `const` evaluation makes these errors, and it can't box them")]

use migrateable::__private::const_panic::{PanicVal, concat_panic};

use crate::migration::{Lock, MigrationDecl, OpDecl, OpKind, TypeDecl};
use crate::schema::{GroupDecl, SpaceDecl};

/// What every chain error ends with
const CHAIN_RULE: &str = "Locked migrations can't be reordered, have migrations inserted before them, or be removed, \
                          except from the start of the list.";

/// The most pieces a message has
const PARTS: usize = 13;

/// Why the history doesn't hold together: a message in pieces, since `const` code can't join strings, and the migration
/// it's about, whose entry in the list it's reported at
#[derive(Clone, Copy, Debug)]
pub struct HistoryError {
    /// The migration's index in the list
    pub at: usize,
    parts: [&'static str; PARTS],
}

impl HistoryError {
    const fn new(at: usize, pieces: &[&'static str]) -> Self {
        let mut parts = [""; PARTS];
        let mut index = 0;
        while index < pieces.len() {
            parts[index] = pieces[index];
            index += 1;
        }
        Self {
            at,
            parts,
        }
    }

    /// Fails the `const` that evaluates it, with its message
    #[track_caller]
    pub const fn fail(&self) -> ! {
        let mut message = [PanicVal::EMPTY; PARTS];
        let mut index = 0;
        while index < PARTS {
            message[index] = PanicVal::write_str(self.parts[index]);
            index += 1;
        }
        concat_panic(&[&message])
    }
}

/// How many spaces the history can meet at most: every space of the schema, and one more for each op, since going back
/// over an op names one space at most
pub const fn capacity(groups: &[GroupDecl], migrations: &[MigrationDecl]) -> usize {
    let mut capacity = 0;
    let mut index = 0;
    while index < groups.len() {
        capacity += groups[index].spaces.len();
        index += 1;
    }
    index = 0;
    while index < migrations.len() {
        capacity += migrations[index].ops.len();
        index += 1;
    }
    capacity
}

/// What the migration at `index` comes after, for `migrateable lock` to write into its lock: the identity of the one
/// listed before it, or when it's first, the schema's `after`, `Some(None)` for the first migration ever written. A
/// locked migration has it in its lock already, so it's `None`.
pub const fn predecessor(after: Option<u128>, migrations: &[MigrationDecl], index: usize) -> Option<Option<u128>> {
    if matches!(migrations[index].lock, Lock::Locked { .. }) {
        return None;
    }
    let mut identity = after;
    let mut listed = 0;
    while listed < index {
        identity = Some(migrations[listed].identity(identity));
        listed += 1;
    }
    Some(identity)
}

/// How far `migrateable prune` can prune the list: past every locked migration, which come first, and the identity the
/// list then starts after, which it writes into the schema's `after`. Drafts stay, since they can still change. Each
/// draft's identity covers the one before it, so it's the same once the schema's `after` stands for those pruned.
pub const fn prune_point(after: Option<u128>, migrations: &[MigrationDecl]) -> (Option<u128>, usize) {
    let mut identity = after;
    let mut index = 0;
    while index < migrations.len() && matches!(migrations[index].lock, Lock::Locked { .. }) {
        identity = Some(migrations[index].identity(identity));
        index += 1;
    }
    (identity, index)
}

/// A space the replay has met, as the states refer to it: one of the schema's, or one as it was before a migration
#[derive(Clone, Copy)]
struct Entry {
    group: &'static str,
    space: SpaceDecl,
}

const NO_ENTRY: Entry = Entry {
    group: "",
    space: SpaceDecl {
        name: "",
        hash: 0,
        derived: false,
        type_text: "",
    },
};

/// The history of a schema with `M` migrations, at most `C` spaces: each one it met, the state before each migration as
/// the spaces in it, and the first error found, which leaves the states before it empty. Only `const` evaluation sees
/// it, and each state is copied out of it at its own size.
pub struct History<const C: usize, const M: usize> {
    entries: [Entry; C],
    /// Before each migration, the entries of its spaces, each group's together
    states: [[usize; C]; M],
    lens: [usize; M],
    /// First error found
    pub error: Option<HistoryError>,
}

impl<const C: usize, const M: usize> History<C, M> {
    /// How many spaces the state before migration `state` has
    pub const fn space_count(&self, state: usize) -> usize {
        self.lens[state]
    }

    /// The spaces of the state before migration `state`, which has `N` of them
    pub const fn spaces<const N: usize>(&self, state: usize) -> [SpaceDecl; N] {
        let mut spaces = [NO_ENTRY.space; N];
        let mut index = 0;
        while index < N {
            spaces[index] = self.entries[self.states[state][index]].space;
            index += 1;
        }
        spaces
    }

    /// How many groups the state before migration `state` has
    pub const fn group_count(&self, state: usize) -> usize {
        let mut count = 0;
        let mut index = 0;
        while index < self.lens[state] {
            if index == 0 || !same(self.group(state, index), self.group(state, index - 1)) {
                count += 1;
            }
            index += 1;
        }
        count
    }

    /// The state before migration `state` as its `N` groups, given its [`spaces`](Self::spaces)
    pub const fn groups<const N: usize>(&self, state: usize, spaces: &'static [SpaceDecl]) -> [GroupDecl; N] {
        let mut groups = [GroupDecl {
            name: "",
            spaces: &[],
        }; N];
        let mut count = 0;
        let mut start = 0;
        while start < spaces.len() {
            let mut end = start + 1;
            while end < spaces.len() && same(self.group(state, end), self.group(state, start)) {
                end += 1;
            }
            groups[count] = GroupDecl {
                name: self.group(state, start),
                spaces: spaces.split_at(end).0.split_at(start).1,
            };
            count += 1;
            start = end;
        }
        groups
    }

    const fn group(&self, state: usize, index: usize) -> &'static str {
        self.entries[self.states[state][index]].group
    }
}

/// Checks `migrations` are each listed once and their chain holds from the schema's `after`, then replays them from the
/// last to the first, starting from the schema's `groups`
pub const fn replay<const C: usize, const M: usize>(
    after: Option<u128>,
    groups: &[GroupDecl],
    migrations: &[MigrationDecl],
) -> History<C, M> {
    assert!(migrations.len() == M, "a history is sized for its list of migrations");
    let mut history = History {
        entries: [NO_ENTRY; C],
        states: [[0; C]; M],
        lens: [0; M],
        error: None,
    };
    if let Err(error) = check_listed_once(migrations) {
        history.error = Some(error);
        return history;
    }
    if let Err(error) = check_chain(after, migrations) {
        history.error = Some(error);
        return history;
    }
    let mut replay = Replay::<C>::new(groups, migrations);
    let mut index = M;
    while index > 0 {
        index -= 1;
        if let Err(error) = replay.undo(index) {
            history.error = Some(error);
            return history;
        }
        let mut slot = 0;
        while slot < replay.len {
            if let Some(entry) = replay.slots[slot].entry {
                history.states[index][history.lens[index]] = entry;
                history.lens[index] += 1;
            }
            slot += 1;
        }
    }
    history.entries = replay.entries;
    history
}

/// The same migration twice would run twice, so it's refused even under another path
const fn check_listed_once(migrations: &[MigrationDecl]) -> Result<(), HistoryError> {
    let mut index = 0;
    while index < migrations.len() {
        let mut earlier = 0;
        while earlier < index {
            if same(migrations[index].path, migrations[earlier].path) {
                let name = migrations[index].name;
                return Err(HistoryError::new(index, &["`", name, "` is listed twice, but a migration runs once"]));
            }
            earlier += 1;
        }
        index += 1;
    }
    Ok(())
}

/// A locked migration has to come after the identity its lock recorded, which is the one listed before it. Listed
/// first, it comes after the schema's `after`, the newest migration pruned, or with no `after` given, after whatever
/// its lock says. Unlocked migrations come last.
const fn check_chain(start: Option<u128>, migrations: &[MigrationDecl]) -> Result<(), HistoryError> {
    if let (Some(start), Some(first)) = (start, migrations.first())
        && let Lock::Locked {
            after,
            ..
        } = first.lock
        && !matches!(after, Some(after) if after == start)
    {
        return Err(HistoryError::new(
            0,
            &[
                "`",
                label(migrations, 0),
                "` is listed first, but it wasn't locked after the migration the schema's `after` names, the newest one \
                 pruned. ",
                CHAIN_RULE,
            ],
        ));
    }
    let mut predecessor = start;
    let mut index = 0;
    while index < migrations.len() {
        let migration = &migrations[index];
        if index > 0
            && let Lock::Locked {
                after,
                ..
            } = migration.lock
        {
            let (name, previous) = (label(migrations, index), label(migrations, index - 1));
            if matches!(migrations[index - 1].lock, Lock::Unlocked) {
                return Err(HistoryError::new(
                    index,
                    &[
                        "`",
                        name,
                        "` is locked, but it's listed after `",
                        previous,
                        "`, which isn't. Unlocked migrations are still being written, so they go at the end.",
                    ],
                ));
            }
            match after {
                None => {
                    return Err(HistoryError::new(
                        index,
                        &[
                            "`",
                            name,
                            "` was locked as the first migration ever written, but the list has `",
                            previous,
                            "` before it. ",
                            CHAIN_RULE,
                        ],
                    ));
                }
                Some(after) if !matches!(predecessor, Some(identity) if identity == after) => {
                    return Err(match listed_as(migrations, after) {
                        Some(locked_after) => HistoryError::new(
                            index,
                            &[
                                "`",
                                name,
                                "` was locked after `",
                                locked_after,
                                "`, but the list has `",
                                previous,
                                "` before it. ",
                                CHAIN_RULE,
                            ],
                        ),
                        None => HistoryError::new(
                            index,
                            &[
                                "`",
                                name,
                                "` was locked after a migration the list no longer has, but the list has `",
                                previous,
                                "` before it. ",
                                CHAIN_RULE,
                            ],
                        ),
                    });
                }
                Some(_) => {}
            }
        }
        predecessor = Some(migration.identity(predecessor));
        index += 1;
    }
    Ok(())
}

/// How messages name the migration at `index`: by its name, or by its path when another listed migration has the same
/// name, so the message can't be read as being about that one
const fn label(migrations: &[MigrationDecl], index: usize) -> &'static str {
    let name = migrations[index].name;
    let mut other = 0;
    while other < migrations.len() {
        if other != index && same(migrations[other].name, name) {
            return migrations[index].path;
        }
        other += 1;
    }
    name
}

/// How messages name the listed migration with this identity
const fn listed_as(migrations: &[MigrationDecl], identity: u128) -> Option<&'static str> {
    let mut predecessor = None;
    let mut index = 0;
    while index < migrations.len() {
        let listed = migrations[index].identity(predecessor);
        if listed == identity {
            return Some(label(migrations, index));
        }
        predecessor = Some(listed);
        index += 1;
    }
    None
}

/// An op, as the index of its migration in the list and its own in the migration
#[derive(Clone, Copy)]
struct At {
    migration: usize,
    op: usize,
}

/// A name in the replay's state
#[derive(Clone, Copy)]
struct Slot {
    group: &'static str,
    name: &'static str,
    /// The hashes of its full name and its group, which find it
    key: u64,
    group_key: u64,
    /// Its space, or none while a later migration needs the name absent, since it adds a space under it or renames one
    /// to it
    entry: Option<usize>,
    /// The op of the nearest later migration that names it, or none for a space of the schema's own
    by: Option<At>,
}

/// Where a name is in the replay's state, if it's there, and where it goes if it isn't: after the rest of its group
#[derive(Clone, Copy)]
struct Found {
    index: Option<usize>,
    insert_at: usize,
}

/// The state of the history as the replay goes back over it
struct Replay<'a, const C: usize> {
    migrations: &'a [MigrationDecl],
    entries: [Entry; C],
    entry_count: usize,
    slots: [Slot; C],
    len: usize,
}

impl<'a, const C: usize> Replay<'a, C> {
    /// The state the schema declares, after every migration
    const fn new(groups: &[GroupDecl], migrations: &'a [MigrationDecl]) -> Self {
        let mut replay = Self {
            migrations,
            entries: [NO_ENTRY; C],
            entry_count: 0,
            slots: [Slot {
                group: "",
                name: "",
                key: 0,
                group_key: 0,
                entry: None,
                by: None,
            }; C],
            len: 0,
        };
        let mut group = 0;
        while group < groups.len() {
            let GroupDecl {
                name: namespace,
                spaces,
            } = groups[group];
            let group_key = fnv(FNV_OFFSET_BASIS, namespace.as_bytes());
            let mut space = 0;
            while space < spaces.len() {
                replay.slots[replay.len] = Slot {
                    group: namespace,
                    name: spaces[space].name,
                    key: fnv(fnv(group_key, b"/"), spaces[space].name.as_bytes()),
                    group_key,
                    entry: Some(replay.add_entry(namespace, spaces[space])),
                    by: None,
                };
                replay.len += 1;
                space += 1;
            }
            group += 1;
        }
        replay
    }

    /// Turns the state after migration `migration` into the state before it
    const fn undo(&mut self, migration: usize) -> Result<(), HistoryError> {
        let migrations = self.migrations;
        if let Err(error) = check_names(migrations, migration) {
            return Err(error);
        }
        let mut op = 0;
        while op < migrations[migration].ops.len() {
            if let Err(error) = self.undo_op(At {
                migration,
                op,
            }) {
                return Err(error);
            }
            op += 1;
        }
        Ok(())
    }

    const fn undo_op(&mut self, at: At) -> Result<(), HistoryError> {
        let op = self.op(at);
        let space = self.find(op.space);
        // Renaming only a held blob space's variants leaves the space under its name as it was, as reading it does
        let kind = match (op.kind, op.to) {
            (OpKind::Rename, None) => OpKind::Read,
            (kind, _) => kind,
        };
        match kind {
            OpKind::Read | OpKind::Change => {
                let left = match kind {
                    OpKind::Change => new_type(op),
                    _ => old_type(op),
                };
                if let Err(error) = self.expect_there(at, op.space, space, left) {
                    return Err(error);
                }
                self.put(at, space);
            }
            OpKind::Add => match self.expect_there(at, op.space, space, new_type(op)) {
                Ok(index) => self.clear(index, at),
                Err(error) => return Err(error),
            },
            OpKind::Remove | OpKind::Discard => {
                if let Err(error) = self.expect_gone(at, space) {
                    return Err(error);
                }
                self.put(at, space);
            }
            OpKind::Rename => {
                let to = op.to.expect("a `Rename` that moves the space declares its new name");
                match self.expect_there(at, to, self.find(to), old_type(op)) {
                    Ok(index) => self.clear(index, at),
                    Err(error) => return Err(error),
                }
                if let Err(error) = self.expect_gone(at, space) {
                    return Err(error);
                }
                self.put(at, space);
            }
        }
        Ok(())
    }

    /// Where the full name `space` is, in one pass that compares hashes and only checks the name when they match
    const fn find(&self, space: &'static str) -> Found {
        let (group, name) = split(space);
        let group_key = fnv(FNV_OFFSET_BASIS, group.as_bytes());
        let key = fnv(fnv(group_key, b"/"), name.as_bytes());
        let mut found = Found {
            index: None,
            insert_at: self.len,
        };
        let mut index = 0;
        while index < self.len {
            let slot = &self.slots[index];
            if slot.key == key && same(slot.name, name) && same(slot.group, group) {
                found.index = Some(index);
                return found;
            }
            if slot.group_key == group_key {
                found.insert_at = index + 1;
            }
            index += 1;
        }
        found
    }

    /// Checks `space`, found at `found`, is there after the migration of `at` as the type it leaves, and isn't derived
    const fn expect_there(&self, at: At, space: &'static str, found: Found, left: TypeDecl) -> Result<usize, HistoryError> {
        let (op, name) = (self.op(at), self.name(at));
        let Some(index) = found.index else {
            // A space that's gone for good, which an earlier migration took away, is that migration's doing
            if same(space, op.space)
                && op.keeps_name()
                && let Some(earlier) = self.taken_away_before(at.migration, space)
            {
                return Err(HistoryError::new(
                    at.migration,
                    &[
                        "migration `",
                        name,
                        "`, field `",
                        op.field,
                        "`: it ",
                        present_tense(op.kind),
                        " `",
                        space,
                        "`, but migration `",
                        self.name(earlier),
                        "` ",
                        past_tense(self.op(earlier).kind),
                        " it before that",
                    ],
                ));
            }
            return Err(HistoryError::new(
                at.migration,
                &[
                    "migration `",
                    name,
                    "`, field `",
                    op.field,
                    "`: `",
                    space,
                    "` is there after it, but the schema doesn't declare it and no later migration removes it",
                ],
            ));
        };
        let slot = self.slots[index];
        let Some(entry) = slot.entry else {
            let later = slot.by.expect("a name is only absent for a later migration");
            let (later_op, later_name) = (self.op(later), self.name(later));
            let leaves = "`, but it already exists at that point, since migration `";
            return Err(match later_op.to {
                Some(to) => HistoryError::new(
                    later.migration,
                    &["migration `", later_name, "` renames `", later_op.space, "` to `", to, leaves, name, "` leaves it there"],
                ),
                None => HistoryError::new(
                    later.migration,
                    &["migration `", later_name, "` adds `", later_op.space, leaves, name, "` leaves it there"],
                ),
            });
        };
        let there = self.entries[entry].space;
        if there.derived {
            return Err(HistoryError::new(
                at.migration,
                &[
                    "migration `",
                    name,
                    "`, field `",
                    op.field,
                    "`: `",
                    space,
                    "` is a derived space, which migrations can't name. Its derivation rebuilds it instead.",
                ],
            ));
        }
        if there.hash != left.hash {
            return Err(match slot.by {
                Some(later) => HistoryError::new(
                    later.migration,
                    &[
                        "migration `",
                        self.name(later),
                        "`, field `",
                        self.op(later).field,
                        "`: its old type is `",
                        there.type_text,
                        "`, but migration `",
                        name,
                        "` left `",
                        left.type_text,
                        "`",
                    ],
                ),
                None => HistoryError::new(
                    at.migration,
                    &[
                        "migration `",
                        name,
                        "`, field `",
                        op.field,
                        "`: it leaves `",
                        space,
                        "` as `",
                        left.type_text,
                        "`, but the schema declares it as `",
                        there.type_text,
                        "`",
                    ],
                ),
            });
        }
        Ok(index)
    }

    /// Checks no later migration still needs the space the op of `at` removes or renames away, found at `found`. One
    /// that's there but that no later migration names was declared again after it, which makes it a new space.
    const fn expect_gone(&self, at: At, found: Found) -> Result<(), HistoryError> {
        if let Some(index) = found.index
            && let Slot {
                entry: Some(_),
                by: Some(later),
                ..
            } = self.slots[index]
        {
            let later_op = self.op(later);
            return Err(HistoryError::new(
                later.migration,
                &[
                    "migration `",
                    self.name(later),
                    "`, field `",
                    later_op.field,
                    "`: it ",
                    present_tense(later_op.kind),
                    " `",
                    later_op.space,
                    "`, but migration `",
                    self.name(at),
                    "` ",
                    past_tense(self.op(at).kind),
                    " it before that",
                ],
            ));
        }
        Ok(())
    }

    /// The op of the nearest migration listed before `migration` that names `space`, if it removes, discards or renames
    /// it away
    const fn taken_away_before(&self, migration: usize, space: &str) -> Option<At> {
        let mut index = migration;
        while index > 0 {
            index -= 1;
            let ops = self.migrations[index].ops;
            let mut op = 0;
            while op < ops.len() {
                if same(ops[op].space, space) {
                    return match ops[op].kind {
                        OpKind::Remove | OpKind::Discard => Some(At {
                            migration: index,
                            op,
                        }),
                        OpKind::Rename if ops[op].to.is_some() => Some(At {
                            migration: index,
                            op,
                        }),
                        _ => None,
                    };
                }
                if let Some(to) = ops[op].to
                    && same(to, space)
                {
                    return None;
                }
                op += 1;
            }
        }
        None
    }

    /// Puts the space the op of `at` has before its migration where `found` says, in its slot or a new one after the
    /// rest of its group
    const fn put(&mut self, at: At, found: Found) {
        let op = self.op(at);
        let (group, name) = split(op.space);
        let ty = old_type(op);
        let entry = self.add_entry(
            group,
            SpaceDecl {
                name,
                hash: ty.hash,
                derived: false,
                type_text: ty.type_text,
            },
        );
        if let Some(index) = found.index {
            self.slots[index].entry = Some(entry);
            self.slots[index].by = Some(at);
            return;
        }
        let group_key = fnv(FNV_OFFSET_BASIS, group.as_bytes());
        let mut moved = self.len;
        while moved > found.insert_at {
            self.slots[moved] = self.slots[moved - 1];
            moved -= 1;
        }
        self.slots[found.insert_at] = Slot {
            group,
            name,
            key: fnv(fnv(group_key, b"/"), name.as_bytes()),
            group_key,
            entry: Some(entry),
            by: Some(at),
        };
        self.len += 1;
    }

    /// Marks the slot at `index` as a name the op of `at` needs absent before its migration
    const fn clear(&mut self, index: usize, at: At) {
        self.slots[index].entry = None;
        self.slots[index].by = Some(at);
    }

    const fn add_entry(&mut self, group: &'static str, space: SpaceDecl) -> usize {
        self.entries[self.entry_count] = Entry {
            group,
            space,
        };
        self.entry_count += 1;
        self.entry_count - 1
    }

    const fn op(&self, at: At) -> OpDecl {
        self.migrations[at.migration].ops[at.op]
    }

    const fn name(&self, at: At) -> &'static str {
        label(self.migrations, at.migration)
    }
}

/// A space appears once in the migration at `at`, and no `Rename` gives a space another field's name or its own
const fn check_names(migrations: &[MigrationDecl], at: usize) -> Result<(), HistoryError> {
    let (ops, name) = (migrations[at].ops, label(migrations, at));
    let mut first = 0;
    while first < ops.len() {
        let mut second = 0;
        while second < ops.len() {
            let (op, other) = (ops[first], ops[second]);
            if second > first && same(op.space, other.space) {
                return Err(HistoryError::new(
                    at,
                    &["migration `", name, "` names `", op.space, "` twice, in fields `", op.field, "` and `", other.field, "`"],
                ));
            }
            if let Some(to) = op.to
                && (same(to, other.space) || second != first && matches!(other.to, Some(other_to) if same(to, other_to)))
            {
                return Err(if second == first {
                    HistoryError::new(
                        at,
                        &["migration `", name, "`, field `", op.field, "`: it renames `", op.space, "` to the name it has"],
                    )
                } else {
                    HistoryError::new(
                        at,
                        &[
                            "migration `",
                            name,
                            "`, field `",
                            op.field,
                            "`: it renames `",
                            op.space,
                            "` to `",
                            to,
                            "`, which field `",
                            other.field,
                            "` names too",
                        ],
                    )
                });
            }
            second += 1;
        }
        first += 1;
    }
    Ok(())
}

const fn old_type(op: OpDecl) -> TypeDecl {
    op.old_type.expect("every op but an `Add` declares its old type")
}

const fn new_type(op: OpDecl) -> TypeDecl {
    op.new_type.expect("a `Change` or an `Add` declares its new type")
}

const fn present_tense(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Read => "reads",
        OpKind::Change => "changes",
        OpKind::Add => "adds",
        OpKind::Remove => "removes",
        OpKind::Discard => "discards",
        OpKind::Rename => "renames",
    }
}

const fn past_tense(kind: OpKind) -> &'static str {
    match kind {
        OpKind::Remove => "removed",
        OpKind::Discard => "discarded",
        _ => "renamed",
    }
}

/// A full name's group and its name in it
const fn split(full: &'static str) -> (&'static str, &'static str) {
    let bytes = full.as_bytes();
    let mut index = 0;
    while bytes[index] != b'/' {
        index += 1;
    }
    let (group, rest) = full.split_at(index);
    (group, rest.split_at(1).1)
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// 64-bit FNV-1a, which tells names apart quickly. A match is still checked against the names themselves.
const fn fnv(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut index = 0;
    while index < bytes.len() {
        hash ^= bytes[index] as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        index += 1;
    }
    hash
}

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}
