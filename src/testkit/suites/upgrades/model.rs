//! The seeded model: a store opened by random releases in random order, crashed now and then, against a reference

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use kerros::Database;
use kerros::testkit::world::*;
use kerros::testkit::{CrashPoint, Raw, Recorded, Rng, TempStore, env_or, mismatches, seed, take_trace, write_rows};

use super::releases::{RELEASES, Release};
use super::*;
use crate::startup::{disagrees, too_old, unlisted};

/// Every type a space of the app holds, with how a random key and value of it are made
macro_rules! kinds {
    ($($kind:ident($space:ty, $key:ty, $value:ty, $random_key:path, $random_value:path, $bulk:literal),)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Kind {
            $($kind,)*
        }

        /// A space's rows, as the reference has them
        #[derive(Clone, Debug, PartialEq)]
        enum Rows {
            $($kind(BTreeMap<$key, $value>),)*
        }

        /// The rows of one kind, which the reference hands out typed
        trait Held: Sized {
            fn wrap(self) -> Rows;

            fn unwrap(rows: Rows) -> Option<Self>;
        }

        $(impl Held for BTreeMap<$key, $value> {
            fn wrap(self) -> Rows {
                Rows::$kind(self)
            }

            fn unwrap(rows: Rows) -> Option<Self> {
                match rows {
                    Rows::$kind(rows) => Some(rows),
                    #[allow(unreachable_patterns)]
                    _ => None,
                }
            }
        })*

        impl Kind {
            fn empty(self) -> Rows {
                match self {
                    $(Self::$kind => Rows::$kind(BTreeMap::new()),)*
                }
            }

            /// How many rows a fresh store starts with in a space of this kind
            fn bulk(self) -> u64 {
                match self {
                    $(Self::$kind => $bulk,)*
                }
            }
        }

        impl Rows {
            fn kind(&self) -> Kind {
                match self {
                    $(Self::$kind(_) => Kind::$kind,)*
                }
            }

            fn len(&self) -> usize {
                match self {
                    $(Self::$kind(rows) => rows.len(),)*
                }
            }

            /// Writes `written` random rows into `name` of the open store and these, and removes `removed` of the rows
            /// there, or every one when `empty`
            fn write(
                &mut self,
                database: &Database<Recorded>,
                name: &str,
                (written, removed, empty): (u64, u64, bool),
                random: &mut fastrand::Rng,
            ) -> Result<()> {
                match self {
                    $(Self::$kind(rows) => {
                        let existing: Vec<$key> = rows.keys().cloned().collect();
                        let removed: Vec<$key> = match (empty, existing.is_empty()) {
                            (true, _) => existing,
                            (false, true) => Vec::new(),
                            (false, false) => (0..removed).map(|_| existing[random.usize(..existing.len())].clone()).collect(),
                        };
                        let written: Vec<($key, $value)> =
                            (0..written).map(|_| ($random_key(random), $random_value(random))).collect();
                        // The store writes the rows first, then removes, so a key in both ends up removed
                        rows.extend(written.iter().cloned());
                        for key in &removed {
                            rows.remove(key);
                        }
                        write_rows::<$space>(database, name, written, removed)
                    })*
                }
            }

            /// Every way the store's rows of `name`, read raw, differ from these
            fn compare(&self, raw: &Raw, name: &str) -> Vec<String> {
                match self {
                    $(Self::$kind(rows) => match raw.typed_rows::<$space>(name) {
                        Ok(stored) => mismatches(stored, rows.clone()).into_iter().map(|problem| format!("`{name}`: {problem}")).collect(),
                        Err(error) => vec![format!("`{name}`: {error:#}")],
                    },)*
                }
            }
        }
    };
}

kinds! {
    Contacts1(Contacts1, ContactKeyV1, ContactV1, contact_key, contact_v1, 5_000),
    Contacts2(Contacts2, ContactKeyV1, ContactV2, contact_key, contact_v2, 5_000),
    Contacts3(Contacts3, ContactKeyV1, ContactV3, contact_key, contact_v3, 5_000),
    Notes1(Notes1, NoteKeyV1, NoteV1, note_key, note_v1, 6_000),
    Notes2(Notes2, NoteKeyV1, NoteV2, note_key, note_v2, 4_000),
    Text(Text, u32, String, label_id, label, 400),
    Events(Events, u32, u64, event_key, event, 600),
    Labels(Labels, TagKeyV1, u32, label_key, label_id, 150),
}

fn contact_key(random: &mut fastrand::Rng) -> ContactKeyV1 {
    ContactKeyV1 {
        id: random.u32(..8_000),
    }
}

fn contact_v1(random: &mut fastrand::Rng) -> ContactV1 {
    ContactV1 {
        name: format!("Contact {}", random.u32(..100_000)),
    }
}

fn contact_v2(random: &mut fastrand::Rng) -> ContactV2 {
    ContactV2 {
        name: contact_v1(random).name,
        email: random.bool().then(|| format!("c{}@example.com", random.u32(..1_000))),
    }
}

fn contact_v3(random: &mut fastrand::Rng) -> ContactV3 {
    let ContactV2 {
        name,
        email,
    } = contact_v2(random);
    ContactV3 {
        name,
        email,
        org: random.bool().then(|| random.u32(..50)),
        notes: random.u32(..20),
    }
}

/// A note of a contact, few enough per contact that writes land on notes that exist, in either space they live in
fn note_key(random: &mut fastrand::Rng) -> NoteKeyV1 {
    NoteKeyV1 {
        contact: random.u32(..8_000),
        at: random.u64(..4),
    }
}

fn note_v1(random: &mut fastrand::Rng) -> NoteV1 {
    NoteV1 {
        text: format!("Note {}", random.u32(..100_000)),
    }
}

fn note_v2(random: &mut fastrand::Rng) -> NoteV2 {
    NoteV2 {
        text: note_v1(random).text,
        pinned: random.bool(),
    }
}

/// A label's text, from few enough that labels share one and collide once keyed by it
fn label(random: &mut fastrand::Rng) -> String {
    format!("label {}", random.u32(..150))
}

fn label_id(random: &mut fastrand::Rng) -> u32 {
    random.u32(..500)
}

fn label_key(random: &mut fastrand::Rng) -> TagKeyV1 {
    TagKeyV1 {
        name: label(random),
    }
}

fn event_key(random: &mut fastrand::Rng) -> u32 {
    random.u32(..800)
}

/// An event, past what trimming keeps about half the time
fn event(random: &mut fastrand::Rng) -> u64 {
    random.u64(..2 * MOST)
}

/// Every space the app holds once it ran the history to `position`, with its kind
fn spaces_at(position: usize) -> Vec<(&'static str, Kind)> {
    let contacts = match position {
        0 => Kind::Contacts1,
        1..=4 => Kind::Contacts2,
        _ => Kind::Contacts3,
    };
    let mut spaces = vec![("app/contacts", contacts)];
    match position {
        0 | 1 => spaces.push(("app/notes", Kind::Notes1)),
        2 | 3 => spaces.push(("app/notes", Kind::Notes2)),
        4..=7 => spaces.extend([("app/pinned", Kind::Notes2), ("app/loose", Kind::Notes2)]),
        _ => spaces.push(("app/pinned", Kind::Notes2)),
    }
    spaces.push(match position {
        0..=2 => ("app/tags", Kind::Text),
        3..=6 => ("app/labels", Kind::Text),
        _ => ("app/labels", Kind::Labels),
    });
    match position {
        0..=5 => spaces.extend([("archive/events", Kind::Events), ("archive/old", Kind::Events)]),
        6..=8 => spaces.push(("archive/events", Kind::Events)),
        _ => spaces.push(("archive/history", Kind::Events)),
    }
    spaces.sort_by_key(|(name, _)| *name);
    spaces
}

/// Every space's rows, by full name
type Spaces = BTreeMap<&'static str, Rows>;

/// Takes the rows of `name` out of `spaces`, as the kind `T`
fn take<T: Held>(spaces: &mut Spaces, name: &str) -> Result<T> {
    let rows = spaces.remove(name).with_context(|| format!("the reference has no `{name}`"))?;
    let kind = rows.kind();
    T::unwrap(rows).with_context(|| format!("the reference holds `{name}` as {kind:?}"))
}

/// How many of `notes` are the contact `id`'s
fn notes_of_contact(notes: &BTreeMap<NoteKeyV1, NoteV2>, id: u32) -> u32 {
    let first = NoteKeyV1 {
        contact: id,
        at: 0,
    };
    let last = NoteKeyV1 {
        contact: id,
        at: u64::MAX,
    };
    notes.range(first..=last).count() as u32
}

/// Runs the history's migration at `position` on the reference, in plain Rust
fn migrate(spaces: &mut Spaces, position: usize) -> Result<()> {
    match position {
        1 => {
            let contacts: BTreeMap<ContactKeyV1, ContactV1> = take(spaces, "app/contacts")?;
            let contacts: BTreeMap<_, _> = contacts.into_iter().map(|(key, contact)| (key, ContactV2::from(contact))).collect();
            spaces.insert("app/contacts", contacts.wrap());
        }
        2 => {
            let notes: BTreeMap<NoteKeyV1, NoteV1> = take(spaces, "app/notes")?;
            let notes: BTreeMap<_, _> = notes.into_iter().map(|(key, note)| (key, NoteV2::from(note))).collect();
            spaces.insert("app/notes", notes.wrap());
        }
        3 => {
            let tags = spaces.remove("app/tags").context("the reference has no tags")?;
            spaces.insert("app/labels", tags);
        }
        4 => {
            let notes: BTreeMap<NoteKeyV1, NoteV2> = take(spaces, "app/notes")?;
            let (pinned, loose): (BTreeMap<_, _>, BTreeMap<_, _>) = notes.into_iter().partition(|(_, note)| note.pinned);
            spaces.insert("app/pinned", pinned.wrap());
            spaces.insert("app/loose", loose.wrap());
        }
        5 => {
            let contacts: BTreeMap<ContactKeyV1, ContactV2> = take(spaces, "app/contacts")?;
            let pinned: BTreeMap<NoteKeyV1, NoteV2> = take(spaces, "app/pinned")?;
            let loose: BTreeMap<NoteKeyV1, NoteV2> = take(spaces, "app/loose")?;
            let contacts: BTreeMap<_, _> = contacts
                .into_iter()
                .map(|(key, contact)| {
                    let notes = notes_of_contact(&pinned, key.id) + notes_of_contact(&loose, key.id);
                    (
                        key,
                        ContactV3 {
                            name: contact.name,
                            email: contact.email,
                            org: None,
                            notes,
                        },
                    )
                })
                .collect();
            spaces.insert("app/contacts", contacts.wrap());
            spaces.insert("app/pinned", pinned.wrap());
            spaces.insert("app/loose", loose.wrap());
        }
        6 => {
            take::<BTreeMap<u32, u64>>(spaces, "archive/old")?;
            let events: BTreeMap<u32, u64> = take(spaces, "archive/events")?;
            spaces.insert(
                "archive/events",
                events.into_iter().map(|(key, event)| (key, event.min(MOST))).collect::<BTreeMap<_, _>>().wrap(),
            );
        }
        7 => {
            let labels: BTreeMap<u32, String> = take(spaces, "app/labels")?;
            let mut by_name = BTreeMap::new();
            for (id, label) in labels {
                by_name
                    .entry(TagKeyV1 {
                        name: label,
                    })
                    .or_insert(id);
            }
            spaces.insert("app/labels", by_name.wrap());
        }
        8 => {
            let mut pinned: BTreeMap<NoteKeyV1, NoteV2> = take(spaces, "app/pinned")?;
            let loose: BTreeMap<NoteKeyV1, NoteV2> = take(spaces, "app/loose")?;
            for (key, note) in loose {
                pinned.entry(key).or_insert(note);
            }
            spaces.insert("app/pinned", pinned.wrap());
        }
        9 => {
            let events = spaces.remove("archive/events").context("the reference has no events")?;
            spaces.insert("archive/history", events);
        }
        10 => {
            let contacts: BTreeMap<ContactKeyV1, ContactV3> = take(spaces, "app/contacts")?;
            let contacts: BTreeMap<_, _> = contacts
                .into_iter()
                .map(|(key, contact)| {
                    let org = Some(key.id % 7);
                    (
                        key,
                        ContactV3 {
                            org,
                            ..contact
                        },
                    )
                })
                .collect();
            spaces.insert("app/contacts", contacts.wrap());
        }
        position => bail!("the history has no migration at {position}"),
    }
    Ok(())
}

/// How often each kind of thing happened over a run, by what it was
#[derive(Default)]
pub struct Tally {
    pub created: BTreeMap<String, u64>,
    pub upgrades: BTreeMap<String, u64>,
    /// How many migrations each open that succeeded ran
    pub migrations_run: BTreeMap<usize, u64>,
    pub crashes: BTreeMap<String, u64>,
    /// Where each crash left the store
    pub crash_left: BTreeMap<String, u64>,
    pub refusals: BTreeMap<String, u64>,
    pub writes: u64,
    pub rows_written: u64,
}

impl Tally {
    fn count(tally: &mut BTreeMap<String, u64>, what: impl Into<String>) {
        *tally.entry(what.into()).or_default() += 1;
    }

    pub fn add(&mut self, other: &Tally) {
        for (mine, theirs) in [
            (&mut self.created, &other.created),
            (&mut self.upgrades, &other.upgrades),
            (&mut self.crashes, &other.crashes),
            (&mut self.crash_left, &other.crash_left),
            (&mut self.refusals, &other.refusals),
        ] {
            for (what, count) in theirs {
                *mine.entry(what.clone()).or_default() += count;
            }
        }
        for (run, count) in &other.migrations_run {
            *self.migrations_run.entry(*run).or_default() += count;
        }
        self.writes += other.writes;
        self.rows_written += other.rows_written;
    }

    pub fn print(&self, what: &str) {
        println!("{what}:");
        println!("  stores created: {:?}", self.created);
        println!("  upgrades: {:?}", self.upgrades);
        println!("  migrations run by an open: {:?}", self.migrations_run);
        println!("  crashes: {:?}", self.crashes);
        println!("  where a crash left the store: {:?}", self.crash_left);
        println!("  refusals: {:?}", self.refusals);
        println!("  writes: {} of {} rows", self.writes, self.rows_written);
    }
}

/// The store and what it should hold
struct Model {
    store: TempStore,
    /// Whether the store exists yet
    created: bool,
    /// How far the store has run the history
    position: usize,
    /// The release that last opened the store, while nothing has changed it since, so writes can go through it
    release: Option<usize>,
    /// How many migrations the store has run in all, as it records
    count: u64,
    spaces: Spaces,
    tally: Tally,
}

/// Why `release` refuses a store at `position`, as its message, or none when it opens it
fn refusal(release: &Release, position: usize) -> Option<String> {
    match release.first() {
        None => (position > 0).then(|| unlisted(NAMES[position])),
        Some(first) if position > release.position => Some(disagrees(NAMES[position], first)),
        Some(first) if position < release.start && position == 0 => Some(too_old(first)),
        Some(first) if position < release.start => Some(disagrees(NAMES[position], first)),
        Some(_) => None,
    }
}

impl Model {
    fn new() -> Result<Self> {
        Ok(Self {
            store: TempStore::new()?,
            created: false,
            position: 0,
            release: None,
            count: 0,
            spaces: Spaces::new(),
            tally: Tally::default(),
        })
    }

    /// Runs the reference from its position to `position`
    fn migrate_to(&mut self, position: usize) -> Result<()> {
        ensure!(position >= self.position, "the store went back from {} to {position}", self.position);
        for next in self.position + 1..=position {
            migrate(&mut self.spaces, next)?;
        }
        self.count += (position - self.position) as u64;
        self.position = position;
        let names: Vec<&str> = self.spaces.keys().copied().collect();
        let expected: Vec<&str> = spaces_at(position).into_iter().map(|(name, _)| name).collect();
        ensure!(names == expected, "the reference holds {names:?} at {position}, not {expected:?}");
        Ok(())
    }

    /// Creates the store with a random release, which puts it at that release's end, and fills every space
    fn create(&mut self, rng: &mut Rng) -> Result<()> {
        let index = match rng.chance(60, "created by the first release") {
            true => 0,
            false => rng.below(RELEASES.len(), "the release that creates it"),
        };
        let release = &RELEASES[index];
        rng.step(format!("create the store with release {}", release.number));
        (release.open)(&self.store)?;
        self.created = true;
        self.position = release.position;
        self.count = 0;
        self.spaces = spaces_at(release.position).into_iter().map(|(name, kind)| (name, kind.empty())).collect();
        self.release = Some(index);
        Tally::count(&mut self.tally.created, format!("by release {}", release.number));
        let mut random = fastrand::Rng::with_seed(rng.range(.., "the rows' seed"));
        let database = (release.recorded)(&self.store)?;
        for (name, rows) in self.spaces.iter_mut() {
            let bulk = rows.kind().bulk();
            rows.write(&database, name, (bulk, 0, false), &mut random)?;
            self.tally.rows_written += bulk;
        }
        drop(database);
        self.check()
    }

    /// Writes random rows into a few spaces, through the release that last opened the store
    fn write(&mut self, rng: &mut Rng) -> Result<()> {
        let release = &RELEASES[self.release.context("no release can write to the store as it is")?];
        rng.step(format!("write at release {}", release.number));
        let database = (release.recorded)(&self.store)?;
        let names: Vec<&'static str> = self.spaces.keys().copied().collect();
        let mut random = fastrand::Rng::with_seed(rng.range(.., "the rows' seed"));
        for _ in 0..rng.range(1..=3, "spaces written") {
            let name = *rng.pick(&names, "a space");
            let written = rng.range(0..300, "rows written");
            let removed = rng.range(0..30, "rows removed");
            let empty = rng.chance(4, "empty it");
            let rows = self.spaces.get_mut(name).expect("the space was picked from these");
            rows.write(&database, name, (written, removed, empty), &mut random)?;
            self.tally.writes += 1;
            self.tally.rows_written += written;
        }
        Ok(())
    }

    /// The releases that open the store as it is, with what each is to the release it's at
    fn opening(&self) -> Vec<usize> {
        (0..RELEASES.len()).filter(|index| refusal(&RELEASES[*index], self.position).is_none()).collect()
    }

    /// What an open of the store at its position by `release` is, as the tally counts it
    fn upgrade(&self, release: &Release) -> String {
        if release.position == self.position {
            return "the release it's at".to_owned();
        }
        let crossed =
            RELEASES.iter().filter(|other| other.position > self.position && other.position <= release.position).count();
        let cut_short = match RELEASES.iter().any(|other| other.position == self.position) {
            true => "",
            false => ", from between two releases",
        };
        match crossed {
            1 => format!("one release on{cut_short}"),
            crossed => format!("{crossed} releases on{cut_short}"),
        }
    }

    /// Opens the store with a random release: usually one that opens it, which runs what's pending, and now and then
    /// one that has to refuse it, which has to leave every file as it was
    fn open(&mut self, rng: &mut Rng) -> Result<()> {
        let opening = self.opening();
        let refusing: Vec<usize> = (0..RELEASES.len()).filter(|index| !opening.contains(index)).collect();
        let index = match !refusing.is_empty() && rng.chance(25, "a release that refuses it") {
            true => *rng.pick(&refusing, "the release"),
            false => *rng.pick(&opening, "the release"),
        };
        let release = &RELEASES[index];
        rng.step(format!("open the store at {} with release {}", self.position, release.number));
        if let Some(message) = refusal(release, self.position) {
            let refused = self.store.refused(|| (release.open)(&self.store))?;
            ensure!(refused == message, "release {} refused the store with:\n{refused}\nnot:\n{message}", release.number);
            let kind = match release.first() {
                None => "a release listing no migrations".to_owned(),
                Some(_) if self.position > release.position => "an older release".to_owned(),
                Some(_) => "a release pruned past the store".to_owned(),
            };
            Tally::count(&mut self.tally.refusals, kind);
            return Ok(());
        }
        let upgrade = self.upgrade(release);
        take_trace();
        (release.open)(&self.store)?;
        let described = take_trace().iter().filter(|point| **point == CrashPoint::Described).count();
        let pending = release.position - self.position;
        ensure!(described == pending, "release {} ran {described} migrations, not {pending}", release.number);
        Tally::count(&mut self.tally.upgrades, upgrade);
        *self.tally.migrations_run.entry(pending).or_default() += 1;
        self.migrate_to(release.position)?;
        self.release = Some(index);
        self.check()
    }

    /// Opens the store in a child with a release that opens it, which dies at a random point that open reaches. The
    /// store is left at a migration between where it was and where the release ends, whatever had committed.
    fn crash(&mut self, rng: &mut Rng) -> Result<()> {
        let opening = self.opening();
        let ahead: Vec<usize> = opening.iter().copied().filter(|index| RELEASES[*index].position > self.position).collect();
        let releases = match !ahead.is_empty() && rng.chance(85, "a release with migrations to run") {
            true => ahead,
            false => opening,
        };
        let release = &RELEASES[*rng.pick(&releases, "the release")];
        rng.step(format!("crash an open of the store at {} with release {}", self.position, release.number));
        let copy = self.store.copy()?;
        take_trace();
        (release.open)(&copy)?;
        let trace = take_trace();
        drop(copy);
        let mut hits: Vec<(CrashPoint, u64)> = Vec::new();
        for point in trace {
            let hit = hits.iter().filter(|(seen, _)| *seen == point).count() as u64 + 1;
            hits.push((point, hit));
        }
        let (point, hit) = *rng.pick(&hits, "the point and hit");
        self.store.crash(release.open, point, hit)?;
        Tally::count(&mut self.tally.crashes, format!("{point:?}"));

        let meta = self.store.raw()?.meta()?;
        let identity = meta.last_migration.as_ref().map(|last| last.identity);
        let position = position_of(identity).with_context(|| format!("the crash left the store at {identity:x?}"))?;
        ensure!(
            (self.position..=release.position).contains(&position),
            "the crash left the store at {position}, outside {}..={}",
            self.position,
            release.position
        );
        let left = match position {
            position if position == self.position => "where it was",
            position if position == release.position => "at the release's end",
            _ => "between two releases",
        };
        Tally::count(&mut self.tally.crash_left, left);
        rng.step(format!("the crash at {point:?} (hit {hit}) left the store at {position}"));
        self.migrate_to(position)?;
        if position > 0 {
            ensure!(meta.last_migration.map(|last| last.count) == Some(self.count), "the crash left another count");
        }
        self.release = None;
        Ok(())
    }

    /// Checks the store against the reference: every space, the store's last migration and the audit
    fn check(&self) -> Result<()> {
        let raw = self.store.raw()?;
        let meta = raw.meta()?;
        let mut problems = raw.audit()?;
        let last = meta.last_migration.map(|last| (last.identity, last.name, last.count));
        let expected = identity(self.position).map(|identity| (identity, NAMES[self.position].to_owned(), self.count));
        if last != expected {
            problems.push(format!("the store's last migration is {last:x?}, not {expected:x?}"));
        }
        let stored: Vec<&str> = meta.spaces.keys().map(String::as_str).collect();
        let names: Vec<&str> = self.spaces.keys().copied().collect();
        if stored != names {
            problems.push(format!("the store has {stored:?}, not {names:?}"));
        }
        for (name, rows) in &self.spaces {
            problems.extend(rows.compare(&raw, name));
        }
        if !problems.is_empty() {
            let shown: Vec<&String> = problems.iter().take(30).collect();
            bail!("the store differs from the reference in {} ways:\n{shown:#?}", problems.len());
        }
        Ok(())
    }

    /// Takes one random step: the store is created first, opened after a crash, and otherwise written, opened or crashed.
    /// A store the newest release opened is now and then put aside for a new one, so the run keeps upgrading.
    fn step(&mut self, rng: &mut Rng) -> Result<()> {
        let newest = RELEASES.last().expect("there are releases").position;
        if self.created && self.position == newest && self.release.is_some() && rng.chance(30, "start a new store") {
            *self = Self {
                tally: std::mem::take(&mut self.tally),
                ..Self::new()?
            };
        }
        if !self.created {
            return self.create(rng);
        }
        if self.release.is_none() {
            return self.open(rng);
        }
        match rng.range(0..100, "what to do") {
            0..35 => self.write(rng),
            35..75 => self.open(rng),
            _ => self.crash(rng),
        }
    }
}

/// Runs the model for `steps` steps from `seed`, failing with the step, the seed and the log
fn run(seed: u64, steps: usize) -> Tally {
    let mut rng = Rng::new(seed);
    let mut model = Model::new().unwrap_or_else(|error| panic!("{error:#}"));
    for _ in 0..steps {
        if let Err(error) = model.step(&mut rng) {
            panic!("{}", rng.report(format!("{error:#}")));
        }
    }
    let sizes: BTreeMap<&str, usize> = model.spaces.iter().map(|(name, rows)| (*name, rows.len())).collect();
    println!("seed {seed}: the store ended at {} with {sizes:?}", model.position);
    model.tally
}

/// Runs `runs` models of `steps` steps each, from seeds following the run's
fn run_models(runs: u64, steps: usize) {
    let mut total = Tally::default();
    for index in 0..runs {
        let seed = seed().wrapping_add(index);
        let tally = run(seed, steps);
        tally.print(&format!("seed {seed}"));
        total.add(&tally);
    }
    total.print("every run");
}

#[test]
fn a_store_opened_by_random_releases_with_crashes_always_matches_its_reference() {
    run_models(env_or("TESTKIT_UPGRADE_RUNS", 2), env_or("TESTKIT_UPGRADE_STEPS", 60));
}

#[test]
#[ignore = "stress"]
fn stress_a_store_opened_by_random_releases_with_crashes_always_matches_its_reference() {
    run_models(env_or("TESTKIT_UPGRADE_RUNS", 10), env_or("TESTKIT_UPGRADE_STEPS", 300));
}
