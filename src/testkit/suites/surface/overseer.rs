//! `Overseer::builder`: every policy applies to the space it names and no other, a space from another database fails
//! `build()`, and a derived space is read-only, rebuilt by its derivation, unless a policy says otherwise
//!
//! Each Overseer is compared with one built without the policy, space by space, and edits go through the path its
//! insert route takes.

#![allow(dead_code, reason = "some spaces are only opened, for Overseer to show")]

use std::collections::BTreeMap;

use anyhow::Result;
use bytes::Bytes;
use kerros::overseer::{Overseer, OverseerBuilder, SpacePolicy};
use kerros::prelude::*;
use kerros::testkit::TempStore;
use kerros::testkit::overseer::{Shown, insert, schema, shown};
use kerros::testkit::world::{ContactNamesV1, ContactSpacesV1, NameKeyV1, OrgSpacesV1, Solo, TagKeyV1, TagV1, chunks};
use kerros::{Database, HeldBlobOptions, HeldBlobSpace, LargeBlobSpace, NoTx, Schema, SpaceGroup, StoreSpace, Variant};

struct FilesV1;

impl migrateable::Derivation for FilesV1 {
    const NAME: &'static str = "FilesV1";
    const FINGERPRINT: u128 = 1;
}

struct RenamesV2;

impl migrateable::Derivation for RenamesV2 {
    const NAME: &'static str = "RenamesV2";
    const FINGERPRINT: u128 = 2;
}

fn held() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![Variant::new("blobs")],
        chunks: chunks(),
    }
}

#[derive(SpaceGroup)]
struct FileSpaces {
    #[space(options = held())]
    files: HeldBlobSpace<u32, u16, u8>,
    #[space(derived_by = FilesV1, options = held())]
    previews: HeldBlobSpace<u32, u16, u8>,
    #[space(derived_by = FilesV1, options = chunks())]
    thumbnails: LargeBlobSpace<u32>,
}

/// The test world's first schema, with held and derived blob spaces beside it
#[derive(Schema)]
struct World {
    contacts: ContactSpacesV1,
    orgs: OrgSpacesV1,
    files: FileSpaces,
}

/// A space whose derivation is renamed between [`Names`] and [`Renames`]
#[derive(SpaceGroup)]
struct Names {
    #[space(derived_by = ContactNamesV1)]
    names: StoreSpace<u32, kerros::Slice>,
}

#[derive(SpaceGroup)]
struct Renames {
    #[space(derived_by = RenamesV2)]
    names: StoreSpace<u32, kerros::Slice>,
}

fn builder(db: &Database<World>) -> OverseerBuilder {
    // The alias's values are org keys, which both `orgs` and `logos` are keyed by, so it needs a target
    Overseer::builder(db).policy(&db.orgs.by_name, |policy| policy.targets(&db.orgs.orgs))
}

/// What `policy` changed from an Overseer without it, space by space
fn changed(db: &Database<World>, policy: impl FnOnce(OverseerBuilder) -> OverseerBuilder) -> Result<BTreeMap<String, Shown>> {
    let baseline = shown(&builder(db).build()?)?;
    let with = shown(&policy(builder(db)).build()?)?;
    assert_eq!(with.keys().collect::<Vec<_>>(), baseline.keys().collect::<Vec<_>>(), "a policy adds or hides no space");
    Ok(with.into_iter().filter(|(space, shown)| baseline[space] != *shown).collect())
}

/// A policy set on a builder, for a case to name
type Policy<'a> = Box<dyn FnOnce(OverseerBuilder) -> OverseerBuilder + 'a>;

fn read_only(reason: &str) -> Shown {
    Shown {
        read_only: Some(reason.to_owned()),
        ..Shown::default()
    }
}

#[test]
fn every_policy_applies_to_the_space_it_names_and_no_other() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<World>()?;
    let baseline = shown(&builder(&db).build()?)?;
    assert_eq!(baseline["contacts/tags"], Shown::default(), "a plain space has no policy of its own");
    assert_eq!(baseline["orgs/by_name"].target.as_deref(), Some("orgs/orgs"));
    assert!(!baseline.contains_key("contacts/search"), "a search space has no rows to show");

    let cases: Vec<(&str, Policy, Shown)> = vec![
        (
            "contacts/tags",
            Box::new(|b| b.policy(&db.contacts.tags, |p| p.read_only("kept by hand"))),
            read_only("kept by hand"),
        ),
        (
            "contacts/notes",
            Box::new(|b| b.policy(&db.contacts.notes, |p| p.max_value_bytes(64))),
            Shown {
                max_value_bytes: Some(64),
                ..Shown::default()
            },
        ),
        (
            "contacts/attachments",
            Box::new(|b| b.policy(&db.contacts.attachments, |p| p.blob_meta(|_, _, _| None))),
            Shown {
                blob_meta: true,
                ..Shown::default()
            },
        ),
        (
            "files/files",
            Box::new(|b| b.policy(&db.files.files, |p| p.blob_meta(|_, _, _| None))),
            Shown {
                read_only: Some("held".to_owned()),
                blob_meta: true,
                ..Shown::default()
            },
        ),
        (
            "orgs/by_name",
            Box::new(|b| b.policy(&db.orgs.by_name, |p| p.targets(&db.orgs.logos))),
            Shown {
                target: Some("orgs/logos".to_owned()),
                ..Shown::default()
            },
        ),
        (
            "contacts/names",
            Box::new(|b| b.policy(&db.contacts.names, SpacePolicy::writable)),
            Shown {
                derived_by: Some("ContactNamesV1".to_owned()),
                ..Shown::default()
            },
        ),
    ];
    for (space, policy, expected) in cases {
        let changed = changed(&db, policy)?;
        assert_eq!(changed.keys().collect::<Vec<_>>(), [space], "only the space the policy names changes");
        assert_eq!(changed[space], expected, "{space}");
    }
    Ok(())
}

#[test]
fn policies_on_one_space_each_take_it_as_the_last_one_left_it() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<World>()?;
    let tags = &db.contacts.tags;
    let overseer = builder(&db)
        .policy(tags, |p| p.max_value_bytes(10))
        .policy(tags, |p| p.read_only("frozen"))
        .policy(tags, |p| p.max_value_bytes(20))
        .build()?;
    let tags = &shown(&overseer)?["contacts/tags"];
    assert_eq!((tags.read_only.as_deref(), tags.max_value_bytes), (Some("frozen"), Some(20)));

    let overseer = builder(&db)
        .policy(&db.contacts.tags, |p| p.read_only("frozen"))
        .policy(&db.contacts.tags, SpacePolicy::writable)
        .build()?;
    assert_eq!(shown(&overseer)?["contacts/tags"], Shown::default(), "writable undoes read-only");
    Ok(())
}

#[test]
fn an_alias_keyed_like_two_spaces_fails_build_until_a_policy_names_its_target() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<World>()?;
    let error = Overseer::builder(&db).build().err().expect("the alias's target is ambiguous").to_string();
    assert!(error.contains("'orgs/by_name'") && error.contains("could point into any of"), "{error}");
    assert!(error.contains("'orgs/orgs'") && error.contains("'orgs/logos'"), "{error}");
    builder(&db).build()?;
    Ok(())
}

#[test]
fn a_policy_on_a_space_from_another_database_fails_build() -> Result<()> {
    let (store, other_store) = (TempStore::new()?, TempStore::new()?);
    let (db, other) = (store.open::<World>()?, other_store.open::<World>()?);

    let error = builder(&db).policy(&other.contacts.tags, |p| p.max_value_bytes(1)).build().err().expect("a foreign space");
    assert_eq!(error.to_string(), "Overseer policy: 'contacts/tags' wasn't opened through this database");

    let error = Overseer::builder(&db)
        .policy(&db.orgs.by_name, |p| p.targets(&other.orgs.orgs))
        .build()
        .err()
        .expect("a foreign target");
    assert_eq!(error.to_string(), "Alias 'orgs/by_name' targets a space that wasn't opened through this database");

    let error = builder(&db)
        .policy(&other.contacts.notes, |p| p.max_value_bytes(1))
        .policy(&db.contacts.tags, |p| p.max_value_bytes(1))
        .policy(&other.contacts.attachments, |p| p.blob_meta(|_, _, _| None))
        .policy(&other.files.files, |p| p.blob_meta(|_, _, _| None))
        .build()
        .err()
        .expect("foreign spaces")
        .to_string();
    for foreign in ["'contacts/notes'", "'contacts/attachments", "'files/files"] {
        assert!(error.contains(foreign), "every foreign space is named, {foreign} too: {error}");
    }
    assert!(!error.contains("contacts/tags"), "and none of its own: {error}");

    // A clone of the database is the same database
    let copy = db.clone();
    let overseer = builder(&copy).policy(&db.contacts.tags, |p| p.max_value_bytes(5)).build()?;
    assert_eq!(shown(&overseer)?["contacts/tags"].max_value_bytes, Some(5));
    Ok(())
}

#[test]
fn a_derived_space_is_read_only_rebuilt_by_its_derivation_unless_a_policy_says_otherwise() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<World>()?;
    let name = NameKeyV1 {
        name: "Ada".to_owned(),
        contact: 1,
    };
    let row = Bytes::from_static(b"row");

    let overseer = builder(&db).policy(&db.contacts.names, |p| p.max_value_bytes(8)).build()?;
    let names = &shown(&overseer)?["contacts/names"];
    assert_eq!(names.read_only.as_deref(), Some("rebuilt by ContactNamesV1"), "a policy that says nothing of it keeps it");
    assert_eq!(names.derived_by.as_deref(), Some("ContactNamesV1"));
    let refused = insert(&overseer, "contacts/names", &name, &row)?;
    assert_eq!(refused, Err("read_only_space: rebuilt by ContactNamesV1".to_owned()));
    assert!(db.contacts.names.is_empty(&NoTx)?, "and nothing was written");
    assert!(schema(&overseer).contains(r#""derivedBy": "ContactNamesV1""#), "the frontend is told which derivation");

    let tag = (
        TagKeyV1 {
            name: "vip".to_owned(),
        },
        TagV1 {
            label: "VIP".to_owned(),
        },
    );
    assert_eq!(insert(&overseer, "contacts/tags", &tag.0, &tag.1)?, Ok(()), "a plain space is written");

    let overseer = builder(&db).policy(&db.contacts.names, |p| p.read_only("rebuilt every night")).build()?;
    assert_eq!(insert(&overseer, "contacts/names", &name, &row)?, Err("read_only_space: rebuilt every night".to_owned()));

    let overseer = builder(&db).policy(&db.contacts.names, SpacePolicy::writable).build()?;
    assert_eq!(insert(&overseer, "contacts/names", &name, &row)?, Ok(()), "a policy can let it be written");
    assert_eq!(db.contacts.names.get(&NoTx, name)?.as_deref(), Some(&b"row"[..]));

    let shown = shown(&builder(&db).policy(&db.files.previews, SpacePolicy::writable).build()?)?;
    assert_eq!(shown["files/thumbnails"].read_only.as_deref(), Some("rebuilt by FilesV1"), "a derived blob space too");
    assert_eq!(shown["files/previews"].read_only.as_deref(), Some("held"), "a held blob space stays read-only whatever");
    assert_eq!(shown["files/previews"].derived_by.as_deref(), Some("FilesV1"));
    Ok(())
}

#[test]
fn a_derived_space_shows_the_derivation_it_was_opened_with() -> Result<()> {
    let store = TempStore::new()?;
    let db = store.open::<Solo<Names>>()?;
    assert_eq!(shown(&Overseer::builder(&db).build()?)?["test/names"].read_only.as_deref(), Some("rebuilt by ContactNamesV1"));
    drop(db);
    let db = store.open::<Solo<Renames>>()?;
    let names = &shown(&Overseer::builder(&db).build()?)?["test/names"];
    assert_eq!(names.read_only.as_deref(), Some("rebuilt by RenamesV2"));
    assert_eq!(names.derived_by.as_deref(), Some("RenamesV2"));
    Ok(())
}
