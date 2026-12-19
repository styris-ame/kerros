use kerros::testkit::{DeclarationHash, Identity};
use kerros::{RkyvSpace, Schema, SpaceGroup};

mod contacts {
    use kerros::testkit::DeclarationHash;
    use kerros::{Discard, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = contacts)]
    #[locked(hash = DropNotes::DECLARATION_HASH, after = none)]
    pub struct DropNotes {
        notes: Discard<RkyvSpace<u32, String>>,
    }
}

/// Named like the one in `contacts`, so only the path tells them apart
mod archive {
    use kerros::testkit::{DeclarationHash, Identity};
    use kerros::{Discard, Migration, RkyvSpace};

    #[derive(Migration)]
    #[migration(group = archive)]
    #[locked(hash = DropNotes::DECLARATION_HASH, after = super::contacts::DropNotes::IDENTITY)]
    pub struct DropNotes {
        notes: Discard<RkyvSpace<u32, String>>,
    }
}

#[derive(kerros::Migration)]
#[migration(group = contacts)]
#[locked(hash = DropTags::DECLARATION_HASH, after = archive::DropNotes::IDENTITY)]
pub struct DropTags {
    tags: kerros::Discard<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    labels: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [contacts::DropNotes, DropTags, archive::DropNotes])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
