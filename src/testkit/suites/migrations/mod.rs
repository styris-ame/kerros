mod blob_renames;
mod declarations;
mod engine;
mod fields;
mod fixed_rows;
mod model;
mod names;
mod real_world;
mod reshape;
mod slots;

use anyhow::Result;
use kerros::testkit::world::*;
use kerros::testkit::{Failed, Migrated, assert_none};
use kerros::{AliasSpace, RkyvSpace};

pub type Contacts = RkyvSpace<ContactKeyV1, ContactV1>;
pub type ContactsV2 = RkyvSpace<ContactKeyV1, ContactV2>;
pub type ContactsV3 = RkyvSpace<ContactKeyV1, ContactV3>;
pub type NotesV2 = RkyvSpace<NoteKeyV1, NoteV2>;
pub type NotesV3 = RkyvSpace<NoteKeyV1, NoteV3>;
pub type Orgs = RkyvSpace<OrgKeyV1, OrgV1>;
pub type OrgsV2 = RkyvSpace<OrgKeyV1, OrgV2>;
pub type Tags = RkyvSpace<TagKeyV1, TagV1>;
pub type TagsV2 = RkyvSpace<TagKeyV2, TagV2>;
pub type Users = RkyvSpace<UserKeyV1, UserV1>;
pub type UsersV2 = RkyvSpace<UserKeyV1, UserV2>;
pub type Pins = RkyvSpace<PinKeyV1, u32>;
pub type OrgNames = AliasSpace<String, OrgKeyV1>;

/// Fails listing every problem the store audit finds, or when the store doesn't record the migration as the one it ran,
/// the first ever, or records a space as derived, which none of these is
pub fn audited(migrated: &Migrated) -> Result<()> {
    assert_none("the audit after the migration", &migrated.audit()?);
    let meta = migrated.raw().meta()?;
    let migration = migrated.migration();
    let last = meta.last_migration.map(|last| (last.identity, last.name, last.count));
    assert_eq!(last, Some((migration.hash, migration.name.to_owned(), 1)), "the store records the migration as run");
    let derived: Vec<&String> =
        meta.spaces.iter().filter(|(_, entry)| entry.derived_by.is_some()).map(|(name, _)| name).collect();
    assert!(derived.is_empty(), "{derived:?} are recorded as derived");
    Ok(())
}

/// Checks the places `spaces` had before the migration are free: a dedicated tree dropped with its settings, no row
/// left under a shared id, and no entry with the old id
pub fn assert_freed(migrated: &Migrated, spaces: &[&str]) -> Result<()> {
    let raw = migrated.raw();
    let meta = raw.meta()?;
    let shared = raw.rows("shared")?;
    for name in spaces {
        let old = &migrated.before().spaces[*name];
        match old.tree.as_str() {
            "shared" => {
                let left = shared.iter().filter(|(key, _)| key.starts_with(&old.id.to_be_bytes())).count();
                assert_eq!(left, 0, "`shared` still holds rows of `{name}`'s old id {}", old.id);
            }
            tree => {
                assert!(!raw.exists(tree), "`{name}`'s old tree `{tree}` is dropped");
                assert!(!meta.trees.contains_key(tree), "and its settings forgotten");
            }
        }
        assert!(meta.spaces.values().all(|entry| entry.id != old.id), "nothing has `{name}`'s old id");
    }
    Ok(())
}

/// Checks a failed migration committed nothing: no entry and no last migration was written. Then that the next open
/// throws its attempt away, leaving every row of every keyspace as it was seeded and the store sound.
pub fn assert_thrown_away(failed: &Failed) -> Result<()> {
    let written = failed.written()?;
    let committed: Vec<&String> = written
        .iter()
        .filter(|row| row.starts_with("meta: space/") || row.starts_with("meta: last_migration"))
        .collect();
    assert!(committed.is_empty(), "the failed migration committed {committed:?}");
    failed.reopen()?;
    assert_eq!(failed.written()?, Vec::<String>::new(), "the next open leaves the store as it was seeded");
    assert_none("the audit after the next open", &failed.store.audit()?);
    Ok(())
}

/// `0..count` in a scattered order, the same on every run, so rows are seeded in another order than their keys'
pub fn scattered(count: u32) -> impl Iterator<Item = u32> {
    let step = (count / 2 + 1..).find(|step| gcd(*step, count) == 1).unwrap_or(1);
    (0..count).map(move |index| ((u64::from(index) * u64::from(step)) % u64::from(count.max(1))) as u32)
}

fn gcd(a: u32, b: u32) -> u32 {
    match b {
        0 => a,
        b => gcd(b, a % b),
    }
}

/// The contact `id` as `ContactV2`: every third has no email, and the rest share theirs with the contact `count / 2`
/// apart, once in capitals, so a rekey by email collides across the whole space
pub fn contact_v2(id: u32, count: u32) -> (ContactKeyV1, ContactV2) {
    let half = count / 2;
    let email = match id % 3 {
        0 => None,
        _ if id >= half => Some(format!("Person{}@Example.org", id - half)),
        _ => Some(format!("person{id}@example.org")),
    };
    let contact = ContactV2 {
        name: format!("Contact {id}"),
        email,
    };
    (
        ContactKeyV1 {
            id,
        },
        contact,
    )
}

/// The notes of `contacts` contacts: the contact `id` has `id % 7` of them, every fifth pinned, and contacts past the
/// last have a few too, whose contact is gone
pub fn notes_v2(contacts: u32) -> Vec<(NoteKeyV1, NoteV2)> {
    (0..contacts + 50)
        .flat_map(|contact| {
            let count = match contact < contacts {
                true => contact % 7,
                false => 2,
            };
            (0..u64::from(count)).map(move |at| {
                let key = NoteKeyV1 {
                    contact,
                    at: at * 1_000 + u64::from(contact % 13),
                };
                let note = NoteV2 {
                    text: format!("Note {at} of contact {contact}, with a few words"),
                    pinned: (u64::from(contact) + at).is_multiple_of(5),
                };
                (key, note)
            })
        })
        .collect()
}

/// The organization `id`, of the region `id % 9`, named so some names come twice
pub fn org_v2(id: u16) -> (OrgKeyV1, OrgV2) {
    let org = OrgV2 {
        name: format!("Org {}", id % 1_500),
        region: (id % 9) as u8,
    };
    (
        OrgKeyV1 {
            id,
        },
        org,
    )
}

/// `length` bytes of hex text that compresses badly, the same for the same `seed`, so a space's size on disk follows
/// what it holds
pub fn noise(seed: u64, length: usize) -> String {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut text = String::with_capacity(length + 8);
    while text.len() < length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        text.push_str(&format!("{:08x}", state as u32));
    }
    text.truncate(length);
    text
}
