use kerros::{Change, Migration, Read, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct AddRememberMe {
    #[migration(via = From)]
    contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
}

/// Written as if `AddRememberMe` hadn't run yet
#[derive(Migration)]
#[migration(group = contacts)]
pub struct TagContacts {
    contacts: Read<RkyvSpace<u32, u32>>,
    tags: kerros::Add<RkyvSpace<u32, String>>,
}

impl Migration for TagContacts {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            tags: old.contacts.map(|_, contact| Ok(contact.to_string())),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    contacts: RkyvSpace<u32, u64>,
    tags: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [AddRememberMe, TagContacts])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
