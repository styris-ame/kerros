A migration is a `#[derive(Migration)]` struct of the spaces it touches, each wrapped in what happens to it.
`Database::open` checks the store against the schema's migrations before writing anything, then runs the ones it hasn't
run, oldest first. Each commits atomically, and one that fails runs again from the start on the next open.

## Wrappers

`Read` reads a space, `Change` rebuilds it under the same name, `Add` creates one and `Rename` moves one, a blob space
and a held blob space's variants included. `Remove` deletes a space whose rows a builder takes over, and `Discard`
deletes one with its rows. `Migration::build` returns a builder per `Add`, and per `Change` without `via`, before any
row is read. Reads belong in the builders' closures.
A builder reads old spaces, or takes rows as they are from `Build::rows` and `Build::one`.

## The migrations list

`#[schema(migrations = [...])]` lists every migration, oldest first, and new ones go at the end. It fails to compile on
a migration whose spaces don't match the ones around it. An empty new space needs no migration.

## Locking

`migrateable lock` writes `#[locked(hash, after = ...)]` on a migration, `after` naming the one listed before it. A
locked migration fails to compile once edited or moved. Unlocked ones go last, and migrateable's `strict` feature
refuses them.

## Pruning

Deleting the oldest migrations prunes them. The oldest one left remembers them through its `after`, and an open refuses
a store that hasn't run them all.

`migrateable prune` prunes every locked one, the newest included. It takes them out of the list and writes the newest
one's identity into the schema as `#[schema(after = 0x…)]`, which then stands in for the first listed migration's
`after`: an open refuses a store that hasn't run them all, a fresh store starts there, and the next migration locked
comes after it. Drafts stay listed, and a store that ran one still finds it, since a draft's identity covers the one
before it. Without `after`, a list pruned to nothing refuses every store that ran one.

## Derived spaces

A space with `#[space(derived_by = ...)]` needs no migration, and no migration can name it. An open empties it when its
type changes, for the app to rebuild.

## The pre-migration backup

With `DatabaseConfig::back_up_before_migrations` set, an open with migrations pending first backs the store up into the
backup path as `pre-migration-{n}.tar.zst`, keeping the newest three. Once a migration commits, an older build refuses
the store, and this archive is the way back.

## Examples

### A new field with a default

```rust
use kerros::{Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
    pub email: Option<String>,
}

impl From<ContactV1> for ContactV2 {
    fn from(contact: ContactV1) -> Self {
        Self { name: contact.name, email: None }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddEmails {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, ContactV1>, RkyvSpace<u32, ContactV2>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, ContactV2>,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

Without the migration, an open refuses a store of `ContactV1` rows:

```text
`contacts/contacts` is stored as `RkyvSpace<u32, ContactV1>` but declared as `RkyvSpace<u32, ContactV2>`. Add a
migration that changes it.
```

### A conversion that can fail

```rust
use kerros::{Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV1 {
    pub username: String,
    pub role: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub enum Role {
    Admin,
    Staff,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV2 {
    pub username: String,
    pub role: Role,
}

impl TryFrom<UserV1> for UserV2 {
    type Error = anyhow::Error;

    fn try_from(user: UserV1) -> anyhow::Result<Self> {
        let role = match user.role.as_str() {
            "admin" => Role::Admin,
            "staff" => Role::Staff,
            other => anyhow::bail!("`{}` has the unknown role `{other}`", user.username),
        };
        Ok(Self { username: user.username, role })
    }
}

#[derive(Migration)]
#[migration(group = users)]
pub struct TypedRoles {
    #[migration(via = TryFrom)]
    users: Change<RkyvSpace<u32, UserV1>, RkyvSpace<u32, UserV2>>,
}

#[derive(SpaceGroup)]
pub struct UserSpaces {
    pub users: RkyvSpace<u32, UserV2>,
}

#[derive(Schema)]
#[schema(migrations = [TypedRoles])]
pub struct Spaces {
    pub users: UserSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### A field from another space

```rust
use kerros::prelude::*;
use kerros::{Change, Database, DatabaseConfig, Migration, NoTx, Read, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ProfileV1 {
    pub full_name: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV1 {
    pub username: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV2 {
    pub username: String,
    pub display_name: String,
}

/// Each user's display name, from the profile under the same id
#[derive(Migration)]
#[migration(group = users)]
pub struct DisplayNames {
    profiles: Read<RkyvSpace<u32, ProfileV1>>,
    users: Change<RkyvSpace<u32, UserV1>, RkyvSpace<u32, UserV2>>,
}

impl Migration for DisplayNames {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old.users.map(|id, user| {
                let display_name = match old.profiles.get(&NoTx, id)? {
                    Some(profile) => profile.full_name.as_str().to_owned(),
                    None => user.username.clone(),
                };
                Ok(UserV2 { username: user.username, display_name })
            }),
        }
    }
}

#[derive(SpaceGroup)]
pub struct UserSpaces {
    pub profiles: RkyvSpace<u32, ProfileV1>,
    pub users: RkyvSpace<u32, UserV2>,
}

#[derive(Schema)]
#[schema(migrations = [DisplayNames])]
pub struct Spaces {
    pub users: UserSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### A count of another space's rows

```rust
use kerros::prelude::*;
use kerros::{Change, Database, DatabaseConfig, Migration, NoTx, Read, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
    pub note_count: u32,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct NoteV1 {
    pub text: String,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct CountNotes {
    notes: Read<RkyvSpace<(u32, u64), NoteV1>>,
    contacts: Change<RkyvSpace<u32, ContactV1>, RkyvSpace<u32, ContactV2>>,
}

impl Migration for CountNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|id, contact| {
                let note_count = old.notes.iter_keys_prefixed(&NoTx, (id,)).count();
                Ok(ContactV2 { name: contact.name, note_count: u32::try_from(note_count)? })
            }),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, ContactV2>,
    pub notes: RkyvSpace<(u32, u64), NoteV1>,
}

#[derive(Schema)]
#[schema(migrations = [CountNotes])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### A fix-up of stored data

`Change` takes the same type on both sides.

```rust
use kerros::{Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
    pub email: Option<String>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct LowercaseEmails {
    contacts: Change<RkyvSpace<u32, ContactV2>, RkyvSpace<u32, ContactV2>>,
}

impl Migration for LowercaseEmails {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|_, contact| {
                let email = contact.email.map(|email| email.trim().to_lowercase());
                Ok(ContactV2 { email, ..contact })
            }),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, ContactV2>,
}

#[derive(Schema)]
#[schema(migrations = [LowercaseEmails])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Dropping rows

```rust
use kerros::{Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct NoteV1 {
    pub text: String,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropBlankNotes {
    notes: Change<RkyvSpace<(u32, u64), NoteV1>, RkyvSpace<(u32, u64), NoteV1>>,
}

impl Migration for DropBlankNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            notes: old.notes.filter_map(|_, note| Ok((!note.text.trim().is_empty()).then_some(note))),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub notes: RkyvSpace<(u32, u64), NoteV1>,
}

#[derive(Schema)]
#[schema(migrations = [DropBlankNotes])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Splitting one space into several

Each target reads the source in the same pass.

```rust
use kerros::{Add, Collision, Database, DatabaseConfig, Migration, Remove, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct SplitFields {
    fields: Remove<RkyvSpace<(u32, String), String>>,
    emails: Add<RkyvSpace<u32, String>>,
    phones: Add<RkyvSpace<u32, String>>,
}

impl Migration for SplitFields {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            emails: old
                .fields
                .filter_rekey(|(contact, field), value| Ok((field == "email").then_some((contact, value))))
                .on_collision(Collision::Fail),
            phones: old
                .fields
                .filter_rekey(|(contact, field), value| Ok((field == "phone").then_some((contact, value))))
                .on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub emails: RkyvSpace<u32, String>,
    pub phones: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [SplitFields])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Merging spaces whose keys never collide

`Collision::Fail` fails the migration on a key that comes twice, naming it.

```rust
use kerros::{Add, Collision, Database, DatabaseConfig, Migration, Remove, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
}

/// Customers and leads, numbered from one sequence
#[derive(Migration)]
#[migration(group = contacts)]
pub struct MergeLeads {
    customers: Remove<RkyvSpace<u32, ContactV1>>,
    leads: Remove<RkyvSpace<u32, ContactV1>>,
    contacts: Add<RkyvSpace<u32, ContactV1>>,
}

impl Migration for MergeLeads {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.customers.copy().chain(old.leads.copy()).on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, ContactV1>,
}

#[derive(Schema)]
#[schema(migrations = [MergeLeads])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Merging spaces whose keys collide

`Collision::Merge` takes the row already built and the arriving one. Rows arrive in `chain` order, each source's in key
order.

```rust
use kerros::{Change, Collision, Database, DatabaseConfig, Migration, Remove, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
    pub phone: Option<String>,
}

/// Contacts imported from a phone, keyed by email like the app's own
#[derive(Migration)]
#[migration(group = contacts)]
pub struct MergeImported {
    contacts: Change<RkyvSpace<String, ContactV1>, RkyvSpace<String, ContactV1>>,
    imported: Remove<RkyvSpace<String, ContactV1>>,
}

impl Migration for MergeImported {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.copy().chain(old.imported.copy()).on_collision(Collision::Merge(Box::new(
                |_, contact, imported| Ok(ContactV1 { phone: contact.phone.or(imported.phone), ..contact }),
            ))),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<String, ContactV1>,
}

#[derive(Schema)]
#[schema(migrations = [MergeImported])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Moving embedded data into a space of its own

```rust
use kerros::{Add, Change, Collision, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
    pub notes: Vec<String>,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct NoteV1 {
    pub text: String,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct NotesOutOfContacts {
    contacts: Change<RkyvSpace<u32, ContactV1>, RkyvSpace<u32, ContactV2>>,
    notes: Add<RkyvSpace<(u32, u16), NoteV1>>,
}

impl Migration for NotesOutOfContacts {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            contacts: old.contacts.map(|_, contact| Ok(ContactV2 { name: contact.name })),
            notes: old
                .contacts
                .flat_map(|id, contact| Ok((0..).zip(contact.notes).map(move |(at, text)| ((id, at), NoteV1 { text }))))
                .on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, ContactV2>,
    pub notes: RkyvSpace<(u32, u16), NoteV1>,
}

#[derive(Schema)]
#[schema(migrations = [NotesOutOfContacts])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### A new lookup space

```rust
use kerros::{Add, AliasSpace, Collision, Database, DatabaseConfig, Migration, Read, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV1 {
    pub username: String,
}

#[derive(Migration)]
#[migration(group = users)]
pub struct UsersByUsername {
    users: Read<RkyvSpace<u32, UserV1>>,
    by_username: Add<AliasSpace<String, u32>>,
}

impl Migration for UsersByUsername {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            by_username: old.users.rekey(|id, user| Ok((user.username, id))).on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct UserSpaces {
    pub users: RkyvSpace<u32, UserV1>,
    pub by_username: AliasSpace<String, u32>,
}

#[derive(Schema)]
#[schema(migrations = [UsersByUsername])]
pub struct Spaces {
    pub users: UserSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Rows the other targets point at

`Build::rows` writes the roles in the same commit as the users that point at them.

```rust
use std::collections::BTreeMap;

use kerros::{Add, Build, Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV1 {
    pub username: String,
    pub admin: bool,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV2 {
    pub username: String,
    pub role: u32,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct RoleV1 {
    pub name: String,
}

const ADMIN: u32 = 1;
const STAFF: u32 = 2;

/// The roles every store starts with
pub fn seeded_roles() -> BTreeMap<u32, RoleV1> {
    BTreeMap::from([(ADMIN, RoleV1 { name: "Admin".to_owned() }), (STAFF, RoleV1 { name: "Staff".to_owned() })])
}

/// Roles in place of the admin flag
#[derive(Migration)]
#[migration(group = users)]
pub struct RolesFromFlags {
    users: Change<RkyvSpace<u32, UserV1>, RkyvSpace<u32, UserV2>>,
    roles: Add<RkyvSpace<u32, RoleV1>>,
}

impl Migration for RolesFromFlags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old.users.map(|_, user| {
                let role = if user.admin { ADMIN } else { STAFF };
                Ok(UserV2 { username: user.username, role })
            }),
            roles: Build::rows(seeded_roles()),
        }
    }
}

#[derive(SpaceGroup)]
pub struct UserSpaces {
    pub users: RkyvSpace<u32, UserV2>,
    pub roles: RkyvSpace<u32, RoleV1>,
}

#[derive(Schema)]
#[schema(migrations = [RolesFromFlags])]
pub struct Spaces {
    pub users: UserSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

A fresh store skips migrations, and gets the same `seeded_roles()` at startup from [seeding](#seeding).

### A new key

```rust
use kerros::{Change, Collision, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct MessageV1 {
    pub contact: u32,
    pub subject: String,
}

/// Messages keyed by contact first, for a contact's messages to scan by prefix
#[derive(Migration)]
#[migration(group = email)]
pub struct MessagesByContact {
    messages: Change<RkyvSpace<u64, MessageV1>, RkyvSpace<(u32, u64), MessageV1>>,
}

impl Migration for MessagesByContact {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            messages: old
                .messages
                .rekey(|id, message| Ok(((message.contact, id), message)))
                .on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct EmailSpaces {
    pub messages: RkyvSpace<(u32, u64), MessageV1>,
}

#[derive(Schema)]
#[schema(migrations = [MessagesByContact])]
pub struct Spaces {
    pub email: EmailSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Dedupe

```rust
use kerros::{Change, Collision, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct TagV1 {
    pub name: String,
    pub uses: u32,
}

/// Tags keyed by their lowercase name, adding up the uses of tags that differ only in case
#[derive(Migration)]
#[migration(group = contacts)]
pub struct DedupeTags {
    tags: Change<RkyvSpace<u32, TagV1>, RkyvSpace<String, TagV1>>,
}

impl Migration for DedupeTags {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.tags.rekey(|_, tag| Ok((tag.name.to_lowercase(), tag))).on_collision(Collision::Merge(Box::new(
                |_, first, second| Ok(TagV1 { uses: first.uses + second.uses, ..first }),
            ))),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub tags: RkyvSpace<String, TagV1>,
}

#[derive(Schema)]
#[schema(migrations = [DedupeTags])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### A single row moved into a `Slot`

`Collision::Fail` fails the migration on a second row rather than keeping either. An `RkyvSpace<(), V>` needs no
migration to become a `Slot<V>`, since both hash alike.

```rust
use kerros::{Change, Collision, Database, DatabaseConfig, Migration, RkyvSpace, Schema, Slot, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct FeedMetaV1 {
    pub revision: u64,
}

/// The feed's one meta row, stored under the key `[0]`, moved into a `Slot`
#[derive(Migration)]
#[migration(group = feed)]
pub struct FeedMetaSlot {
    meta: Change<RkyvSpace<[u8; 1], FeedMetaV1>, Slot<FeedMetaV1>>,
}

impl Migration for FeedMetaSlot {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            meta: old.meta.rekey(|_, meta| Ok(((), meta))).on_collision(Collision::Fail),
        }
    }
}

#[derive(SpaceGroup)]
pub struct FeedSpaces {
    pub meta: Slot<FeedMetaV1>,
}

#[derive(Schema)]
#[schema(migrations = [FeedMetaSlot])]
pub struct Spaces {
    pub feed: FeedSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### References fixed after a new key

The rows that refer to a rekeyed space take their new key from the same function.

```rust
use kerros::prelude::*;
use kerros::{Change, Collision, Database, DatabaseConfig, Migration, NoTx, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct OrgV1 {
    pub name: String,
    pub domain: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
    pub org: u32,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
    pub org: Option<String>,
}

fn org_key(domain: &str) -> String {
    domain.to_lowercase()
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct OrgsByDomain {
    orgs: Change<RkyvSpace<u32, OrgV1>, RkyvSpace<String, OrgV1>>,
    contacts: Change<RkyvSpace<u32, ContactV1>, RkyvSpace<u32, ContactV2>>,
}

impl Migration for OrgsByDomain {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            orgs: old.orgs.rekey(|_, org| Ok((org_key(&org.domain), org))).on_collision(Collision::Fail),
            contacts: old.contacts.map(|_, contact| {
                let org = old.orgs.get(&NoTx, contact.org)?.map(|org| org_key(org.domain.as_str()));
                Ok(ContactV2 { name: contact.name, org })
            }),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub orgs: RkyvSpace<String, OrgV1>,
    pub contacts: RkyvSpace<u32, ContactV2>,
}

#[derive(Schema)]
#[schema(migrations = [OrgsByDomain])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Folding one space into another's rows

The builder reads the removed space by prefix, which `consuming` declares.

```rust
use kerros::prelude::*;
use kerros::{Change, Database, DatabaseConfig, Migration, NoTx, Remove, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV1 {
    pub username: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct UserV2 {
    pub username: String,
    pub pinned: Vec<u32>,
}

/// Each user's pinned contacts, from a space of `(user, contact)` keys
#[derive(Migration)]
#[migration(group = users)]
pub struct PinsIntoUsers {
    users: Change<RkyvSpace<u32, UserV1>, RkyvSpace<u32, UserV2>>,
    #[migration(space = "contacts/pins")]
    pins: Remove<RkyvSpace<(u32, u32), ()>>,
}

impl Migration for PinsIntoUsers {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            users: old
                .users
                .map(|id, user| {
                    let pins = old.pins.iter_keys_prefixed(&NoTx, (id,));
                    let pinned = pins.map(|key| Ok(key?.get().1)).collect::<anyhow::Result<_>>()?;
                    Ok(UserV2 { username: user.username, pinned })
                })
                .consuming(&old.pins),
        }
    }
}

#[derive(SpaceGroup)]
pub struct UserSpaces {
    pub users: RkyvSpace<u32, UserV2>,
}

#[derive(Schema)]
#[schema(migrations = [PinsIntoUsers])]
pub struct Spaces {
    pub users: UserSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

Without `.consuming(&old.pins)`, the open refuses the migration before writing anything:

```text
migration `PinsIntoUsers` removes `contacts/pins`, but no builder reads its rows. If a builder reads them by key, add
`.consuming(&old.pins)` to it. Use `Discard` if they're meant to be dropped.
```

### A rename, and a move to another group

```rust
use kerros::{Database, DatabaseConfig, Migration, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct TidyNames {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
    #[migration(to = "email/templates")]
    templates: Rename<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub organizations: RkyvSpace<u32, String>,
}

#[derive(SpaceGroup)]
pub struct EmailSpaces {
    pub templates: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [TidyNames])]
pub struct Spaces {
    pub contacts: ContactSpaces,
    pub email: EmailSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Renaming a group

The schema's field names the group, and each of its spaces is renamed into the new one. Derived spaces need no rename.

```rust
use kerros::{Database, DatabaseConfig, Migration, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct ContactsToCrm {
    #[migration(to = "crm/contacts")]
    contacts: Rename<RkyvSpace<u32, String>>,
    #[migration(to = "crm/notes")]
    notes: Rename<RkyvSpace<(u32, u64), String>>,
}

#[derive(SpaceGroup)]
pub struct CrmSpaces {
    pub contacts: RkyvSpace<u32, String>,
    pub notes: RkyvSpace<(u32, u64), String>,
}

#[derive(Schema)]
#[schema(migrations = [ContactsToCrm])]
pub struct Spaces {
    pub crm: CrmSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Renaming a blob space and its variants

A `Rename` takes a `LargeBlobSpace` or a `HeldBlobSpace`, and `variants` renames a held blob space's variants, with or
without `to`. Only the store's records change. Every part keeps its id and its rows, and no blob is copied, however
many the space holds. A variant the store doesn't have is skipped, as a store that never had it needs nothing renamed.
A misspelled one is skipped the same way and leaves the old variant stored, which the open refuses once the migration
has run. Restoring the pre-migration backup undoes it. A variant renamed onto one the store already has with blobs
fails the migration, which commits nothing.

```rust
use kerros::{
    BlobOptions, Database, DatabaseConfig, Dedicated, HeldBlobOptions, HeldBlobSpace, Migration, Rename, Schema,
    SpaceGroup, Variant,
};

#[derive(Migration)]
#[migration(group = files)]
pub struct NameUploads {
    #[migration(to = "uploads/files", variants("blobs" = "display", "originals" = "original"))]
    files: Rename<HeldBlobSpace<u32, u32, u8>>,
}

const DISPLAY: Variant = Variant::new("display");
const ORIGINAL: Variant = Variant::new("original");

fn options() -> HeldBlobOptions {
    HeldBlobOptions {
        blobs: vec![DISPLAY, ORIGINAL],
        chunks: Dedicated::new(8 * 1024 * 1024).blob(BlobOptions::default()),
    }
}

#[derive(SpaceGroup)]
pub struct UploadSpaces {
    #[space(options = options())]
    pub files: HeldBlobSpace<u32, u32, u8>,
}

#[derive(Schema)]
#[schema(migrations = [NameUploads])]
pub struct Spaces {
    pub uploads: UploadSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Dropping a space

```rust
use kerros::{Database, DatabaseConfig, Discard, LargeBlobSpace, Migration, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropThumbnails {
    thumbnails: Discard<LargeBlobSpace<u32>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropThumbnails])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Starting a space over with a new type

A name discarded and declared again is a new empty space.

```rust
use kerros::{Database, DatabaseConfig, Discard, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct SessionV1 {
    pub user: u32,
    pub expires_at: u64,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct SessionV2 {
    pub user: u32,
    pub expires_at: u64,
    pub remember_me: bool,
}

#[derive(Migration)]
#[migration(group = users)]
pub struct ResetSessions {
    sessions: Discard<RkyvSpace<u64, SessionV1>>,
}

#[derive(SpaceGroup)]
pub struct UserSpaces {
    pub sessions: RkyvSpace<u64, SessionV2>,
}

#[derive(Schema)]
#[schema(migrations = [ResetSessions])]
pub struct Spaces {
    pub users: UserSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

### Seeding

A `Flag` set in the same transaction as the seeds marks a store as seeded. A crash before the commit leaves it unset,
and the next start seeds again. Rows deleted after that stay deleted.

Migrations run on existing stores and never on fresh ones. For an app whose stores predate seeding, the migration that
adds the flag sets it, and only fresh stores are seeded.

```rust
use kerros::prelude::*;
use kerros::{Add, Build, Database, DatabaseConfig, Flag, Migration, NoTx, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = app)]
pub struct AddSeeded {
    seeded: Add<Flag>,
}

impl Migration for AddSeeded {
    fn build<'a>(_: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            seeded: Build::one(()),
        }
    }
}

#[derive(SpaceGroup)]
pub struct AppSpaces {
    pub seeded: Flag,
    pub roles: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [AddSeeded])]
pub struct Spaces {
    pub app: AppSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;

let mut tx = database.write_tx()?;
if !database.app.seeded.is_set(&tx)? {
    database.app.roles.insert(&mut tx, 1, &"Admin".to_owned())?;
    database.app.seeded.set(&mut tx)?;
}
tx.commit()??;
# assert!(database.app.roles.contains_key(&NoTx, 1)?);
# Ok::<_, anyhow::Error>(())
```

### Two migrations in order

`AddPhones` reads contacts as `AddEmails` left them.

```rust
use kerros::{Change, Database, DatabaseConfig, Migration, RkyvSpace, Schema, SpaceGroup};
use migrateable::Locked;
use rkyv::{Archive, Deserialize, Serialize};

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV1 {
    pub name: String,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV2 {
    pub name: String,
    pub email: Option<String>,
}

#[derive(Locked, Archive, Serialize, Deserialize)]
pub struct ContactV3 {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
}

impl From<ContactV1> for ContactV2 {
    fn from(contact: ContactV1) -> Self {
        Self { name: contact.name, email: None }
    }
}

impl From<ContactV2> for ContactV3 {
    fn from(contact: ContactV2) -> Self {
        Self { name: contact.name, email: contact.email, phone: None }
    }
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddEmails {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, ContactV1>, RkyvSpace<u32, ContactV2>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddPhones {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, ContactV2>, RkyvSpace<u32, ContactV3>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub contacts: RkyvSpace<u32, ContactV3>,
}

#[derive(Schema)]
#[schema(migrations = [AddEmails, AddPhones])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<Spaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

Listed as `[AddPhones, AddEmails]`, the schema fails to compile:

```text
error[E0080]: evaluation panicked: migration `AddEmails`, field `contacts`: it leaves `contacts/contacts` as
`RkyvSpace<u32, ContactV2>`, but the schema declares it as `RkyvSpace<u32, ContactV3>`
```

### Pruning

Pruning needs the migrations locked, since a draft has no `after` to remember the ones before it. The migrations here
are drafts to keep the example short.

```rust
use kerros::{Change, Database, DatabaseConfig, Discard, Migration, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct WidenScores {
    #[migration(via = From)]
    scores: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameScores {
    #[migration(to = "ratings")]
    scores: Rename<RkyvSpace<u32, u64>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropVisits {
    visits: Discard<RkyvSpace<u32, u64>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    pub ratings: RkyvSpace<u32, u64>,
}

#[derive(Schema)]
#[schema(migrations = [WidenScores, RenameScores, DropVisits])]
pub struct Spaces {
    pub contacts: ContactSpaces,
}

// With `WidenScores` and `RenameScores` pruned, and their structs deleted
#[derive(Schema)]
#[schema(migrations = [DropVisits])]
pub struct PrunedSpaces {
    pub contacts: ContactSpaces,
}

# let folder = tempfile::tempdir()?;
let database = Database::<PrunedSpaces>::open(DatabaseConfig::new(folder.path()))?;
# Ok::<_, anyhow::Error>(())
```

A store that has only run `WidenScores` is refused by the pruned list:

```text
This store's last migration is `WidenScores`, which isn't in this build's list, and isn't the one the list's first
migration, `DropVisits`, comes after. The store is older than the oldest migration this build has (open it with an
older release first), or it ran migrations this build doesn't have (a newer build, another branch, or an unlocked
migration edited since it ran).
```

Once they're locked, `migrateable prune` prunes all three, `DropVisits` included, and leaves the schema starting after
it:

```text
#[derive(Schema)]
#[schema(migrations = [], after = 0x…)]
pub struct Spaces {
    pub contacts: ContactSpaces,
}
```

The next migration written is locked after `DropVisits`, and a store that hasn't run `DropVisits` is still refused:

```text
This store's last migration is `RenameScores`, which isn't the one this build's schema starts after, the newest one it
pruned. The store is older than that (open it with an older release first), or it ran migrations this build doesn't
have (a newer build or another branch).
```
