use kerros::{RkyvSpace, Schema, SpaceGroup};

mod contacts {
    use kerros::{Change, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct AddRememberMe {
        #[migration(via = From)]
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
    }

    /// Written as if `AddRememberMe` had left `u32`
    #[derive(Migration)]
    #[migration(group = contacts)]
    pub struct ContactNames {
        contacts: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, String>>,
    }

    impl Migration for ContactNames {
        fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
            Self::New {
                contacts: old.contacts.map(|_, id| Ok(id.to_string())),
            }
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    contacts: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [contacts::AddRememberMe, contacts::ContactNames])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
