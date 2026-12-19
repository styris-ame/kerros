//! The testkit's own harness, each piece proved on a small case
//!
//! Stores, the audit, the crash switch, run_migration and the logged rng.

use anyhow::Result;
use kerros::testkit::scenarios::seeded_world;
use kerros::testkit::store::Entry;
use kerros::testkit::world::{
    AddEmails, ContactKeyV1, ContactKeyV2, ContactV1, ContactV2, NoteKeyV1, NoteV2, PinNotes, SplitPinnedNotes, WidenContactKeys,
    WorldV1, WorldV1WithRegions, WorldV3, contact,
};
use kerros::testkit::{CrashPoint, Rng, assert_none, opening, rows, run_migration};
use kerros::{MigrationSpaces, RkyvSpace};

type Contacts = RkyvSpace<ContactKeyV1, ContactV1>;
type Notes = RkyvSpace<NoteKeyV1, NoteV2>;

#[test]
fn a_store_opens_reopens_and_audits_clean() -> Result<()> {
    let store = seeded_world(100, 5)?;
    assert_none("the audit of a fresh store", &store.audit()?);

    let raw = store.raw()?;
    let meta = raw.meta()?;
    let notes = &meta.spaces["contacts/notes"];
    assert_eq!(notes.tree, format!("space#{}", notes.id), "notes live in a tree of their own");
    assert!(raw.keyspaces().contains(&notes.tree) && raw.keyspaces().contains(&"shared".to_owned()));
    assert_eq!(raw.space_rows("contacts/contacts")?.len(), 100);
    assert_eq!(raw.space_rows("contacts/notes")?.len(), 50);
    assert_eq!(meta.rebuilds.iter().collect::<Vec<_>>(), ["ContactNamesV1"], "the new derived spaces owe their rebuild");
    drop(raw);

    store.with::<WorldV1WithRegions, _>(|database| {
        assert_eq!(rows(&database.contacts.contacts)?, (0..100).map(contact).collect::<Vec<_>>());
        assert!(rows(&database.regions.regions)?.is_empty());
        Ok(())
    })?;
    assert_none("the audit after reopening with another schema", &store.audit()?);
    assert!(store.raw()?.meta()?.spaces.contains_key("regions/regions"));

    let refused = store.open::<WorldV1>().err().map(|error| format!("{error:#}"));
    let undeclared = "`regions/regions` is stored but not declared. Add a migration that removes or discards it, or declare \
                      it again.";
    assert_eq!(refused.as_deref(), Some(undeclared));
    Ok(())
}

#[test]
fn the_audit_catches_what_a_bug_might_leave() -> Result<()> {
    type Plant = fn(&kerros::testkit::Raw, u16) -> Result<()>;
    let cases: [(&str, Plant, &[&str]); 5] = [
        (
            "a tree whose recorded settings aren't the ones it was created with",
            |raw, notes| raw.plant_tree_record(&format!("space#{notes}"), &kerros::testkit::world::chunks()),
            &["the tree `space#{notes}` doesn't keep large values apart, but its recorded settings say it does"],
        ),
        (
            "a stray tree",
            |raw, _| raw.insert("space#77", b"key", b"value"),
            &["the tree `space#77` belongs to no space, and holds 1 rows"],
        ),
        (
            "a stray row in `shared`",
            |raw, _| raw.insert("shared", &[0xab, 0xcd, 1], b"value"),
            &["`shared` holds 1 rows under the id 43981, which no space there has"],
        ),
        (
            "a missing tree",
            |raw, notes| raw.delete_keyspace(&format!("space#{notes}")),
            &["the tree `space#{notes}` of \
                                                                                        `contacts/notes` doesn't exist"],
        ),
        (
            "a stale migration in progress",
            |raw, _| raw.plant_migration_in_progress(0x1234, &[(200, "shared")]),
            &[
                "`next_space_id` is {next}, but the id 200 is in use",
                "a migration is in progress, 0x1234, with the ids [(200, \"shared\")]",
            ],
        ),
    ];
    for (planted, plant, expected) in cases {
        let store = seeded_world(10, 3)?;
        let raw = store.raw()?;
        let meta = raw.meta()?;
        let notes = meta.spaces["contacts/notes"].id;
        let next = meta.next_space_id.expect("ids were handed out");
        plant(&raw, notes)?;
        drop(raw);
        let expected: Vec<String> = expected
            .iter()
            .map(|problem| problem.replace("{notes}", &notes.to_string()).replace("{next}", &next.to_string()))
            .collect();
        assert_eq!(store.audit()?, expected, "{planted}");
    }
    Ok(())
}

#[test]
fn the_audit_catches_parts_of_one_space_recorded_as_different_types() -> Result<()> {
    let store = seeded_world(1, 1)?;
    let raw = store.raw()?;
    let parts: Vec<(String, Entry)> =
        raw.meta()?.spaces.into_iter().filter(|(name, _)| name.starts_with("contacts/attachments.")).collect();
    let ([(first, _), ..], Some((last, entry))) = (&parts[..], parts.last()) else {
        panic!("a blob space has more than one part: {parts:?}");
    };
    let changed = Entry {
        hash: entry.hash ^ 1,
        ..entry.clone()
    };
    raw.plant_entry(last, &changed)?;
    drop(raw);
    let expected = format!("`{first}` and `{last}` are parts of `contacts/attachments`, but are recorded as different types");
    assert_eq!(store.audit()?, [expected]);
    Ok(())
}

#[test]
fn a_crash_child_never_starts_on_a_store_thats_open() -> Result<()> {
    let store = seeded_world(1, 1)?;
    let database = store.open::<WorldV1>()?;
    let refused = store.crash(opening::<WorldV3>, CrashPoint::Reserved, 1).err().map(|error| error.to_string());
    assert!(refused.is_some_and(|error| error.ends_with("is open, so a crash child couldn't open it. Drop its database first.")));
    drop(database);
    store.crash(opening::<WorldV3>, CrashPoint::Reserved, 1)?;
    Ok(())
}

#[test]
fn a_crash_dies_at_its_point_and_leaves_what_a_real_crash_would() -> Result<()> {
    let store = seeded_world(1_000, 10)?;
    let before = store.raw()?.meta()?;
    let crashed = store.crash(opening::<WorldV3>, CrashPoint::Reserved, 1)?;
    assert_eq!((crashed.point, crashed.hit), (CrashPoint::Reserved, 1));

    let raw = store.raw()?;
    let meta = raw.meta()?;
    let (identity, reserved) = meta.in_progress.clone().expect("the reservation was synced before the crash");
    assert_eq!(identity, AddEmails::DECLARATION.identity(None), "the first pending migration reserved its target");
    let [(id, tree)] = &reserved[..] else {
        panic!("`AddEmails` builds one target, not {reserved:?}");
    };
    assert_eq!((tree.as_str(), u32::from(*id) + 1), ("shared", meta.next_space_id.expect("the ids taken are recorded")));
    assert_eq!(meta.spaces, before.spaces, "nothing is committed");
    assert_eq!(meta.last_migration, None);
    assert!(raw.rows("shared")?.iter().all(|(key, _)| key[..2] != id.to_be_bytes()), "the target holds nothing yet");
    drop(raw);
    assert_eq!(store.archives()?, ["pre-migration-1.tar.zst"], "the backup landed before the migration started");

    let migrated = store.with::<WorldV3, _>(|database| rows(&database.contacts.contacts))?;
    let expected: Vec<(ContactKeyV1, ContactV2)> = (0..1_000).map(contact).map(|(key, value)| (key, value.into())).collect();
    assert_eq!(migrated, expected);
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.spaces["contacts/contacts"].id, *id, "the id handed back is the one the rerun takes");
    assert_eq!(meta.last_migration.map(|last| (last.name, last.count)), Some(("PinNotes".to_owned(), 2)));
    assert_none("the audit after the rerun", &store.audit()?);
    Ok(())
}

#[test]
fn a_crash_dies_at_exactly_the_hit_it_was_given() -> Result<()> {
    let store = seeded_world(100, 10)?;
    store.crash(opening::<WorldV3>, CrashPoint::Reserved, 2)?;
    let meta = store.raw()?.meta()?;
    assert_eq!(meta.last_migration.map(|last| (last.name, last.count)), Some(("AddEmails".to_owned(), 1)));
    let (identity, _) = meta.in_progress.expect("the second migration reserved its target");
    assert_eq!(identity, PinNotes::DECLARATION.identity(Some(AddEmails::DECLARATION.identity(None))));

    drop(store.open::<WorldV3>()?);
    assert_none("the audit after the rerun", &store.audit()?);
    Ok(())
}

#[test]
fn a_crash_child_that_gets_past_its_hit_fails() -> Result<()> {
    let store = seeded_world(10, 1)?;
    let before = store.dump()?;
    for (point, hit) in [(CrashPoint::Building, 1), (CrashPoint::Reserved, 3)] {
        let error = format!("{:#}", store.crash(opening::<WorldV1>, point, hit).expect_err("the child got past it"));
        let expected = format!("The crash child never died at {} (hit {hit}):", point.name());
        assert!(error.starts_with(&expected), "{error}");
        assert!(error.contains("and the body returned Ok(())"), "{error}");
    }
    assert_eq!(store.dump()?, before, "an open with nothing to do wrote nothing");
    Ok(())
}

#[test]
fn run_migration_runs_a_migration_through_the_engine() -> Result<()> {
    let migrated = run_migration::<WidenContactKeys>()?.seed::<Contacts>("contacts/contacts", (0..500).map(contact))?.run()?;
    let expected: Vec<(ContactKeyV2, ContactV2)> =
        (0..500).map(contact).map(|(key, value)| (ContactKeyV2::from(key), value.into())).collect();
    assert_eq!(migrated.rows::<RkyvSpace<ContactKeyV2, ContactV2>>("contacts/contacts")?, expected);
    assert_eq!(migrated.spaces(), ["contacts/contacts"]);
    assert_none("the audit after the migration", &migrated.audit()?);
    let wrong = migrated.rows::<Contacts>("contacts/contacts").err().map(|error| error.to_string());
    assert!(wrong.is_some_and(|error| error.contains("not as")), "a space is only read as the type it's stored as");
    assert_eq!(migrated.close().archives()?, ["pre-migration-1.tar.zst"]);

    let note = |at: u64| {
        let key = NoteKeyV1 {
            contact: 1,
            at,
        };
        let note = NoteV2 {
            text: format!("Note {at}"),
            pinned: at.is_multiple_of(3),
        };
        (key, note)
    };
    let migrated = run_migration::<SplitPinnedNotes>()?.seed::<Notes>("contacts/notes", (0..300).map(note))?.run()?;
    let pinned: Vec<_> = (0..300).map(note).filter(|(_, note)| note.pinned).collect();
    let loose: Vec<_> = (0..300).map(note).filter(|(_, note)| !note.pinned).collect();
    assert_eq!(migrated.rows::<Notes>("contacts/pinned")?, pinned);
    assert_eq!(migrated.rows::<Notes>("contacts/loose")?, loose);
    assert_eq!(migrated.spaces(), ["contacts/loose", "contacts/pinned"]);
    assert_none("the audit after the split", &migrated.audit()?);
    Ok(())
}

#[test]
fn a_migration_run_on_nothing_seeded_reads_its_spaces_as_empty() -> Result<()> {
    let migrated = run_migration::<AddEmails>()?.run()?;
    assert_eq!(migrated.rows::<RkyvSpace<ContactKeyV1, ContactV2>>("contacts/contacts")?, []);
    assert_none("the audit", &migrated.audit()?);
    Ok(())
}

#[test]
fn the_rng_logs_every_choice_under_its_step_and_repeats_from_its_seed() {
    let draw = |seed| {
        let mut rng = Rng::new(seed);
        rng.step("seed rows");
        let rows = rng.range(1..1_000, "rows");
        rng.step("pick a migration");
        let picked = *rng.pick(&["split", "merge", "rename"], "migration");
        let crash = rng.chance(50, "crash");
        (rng.log().to_vec(), rows, picked, crash, rng.report("the store lost a row"))
    };
    let (log, rows, picked, crash, report) = draw(7);
    assert_eq!(
        log,
        [
            "step 1: seed rows".to_owned(),
            format!("  1: rows = {rows}"),
            "step 2: pick a migration".to_owned(),
            format!("  2: migration = {picked:?}"),
            format!("  2: crash = {crash}"),
        ]
    );
    assert!(report.starts_with("the store lost a row\nat step 2 of the run with seed 7"), "{report}");
    assert!(report.ends_with(&log.join("\n")), "{report}");
    assert_eq!(draw(7).0, log, "a seed repeats its run");
}

#[test]
fn the_audit_catches_a_backup_left_half_done() -> Result<()> {
    let store = seeded_world(1, 1)?;
    std::fs::create_dir_all(store.backups().join("pre-migration.staging").join("export"))?;
    std::fs::write(store.backups().join("pre-migration-1.tar.zst.incoming"), b"partial")?;
    assert_eq!(
        store.audit()?,
        [
            "the backup folder still holds `pre-migration-1.tar.zst.incoming`, left by a backup that didn't finish",
            "the backup folder still holds `pre-migration.staging`, left by a backup that didn't finish",
        ]
    );
    Ok(())
}
