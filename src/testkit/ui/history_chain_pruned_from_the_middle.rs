use kerros::testkit::{DeclarationHash, Identity};
use kerros::{Discard, Migration, RkyvSpace, Schema, SpaceGroup};

/// What came before `DropLabels` when it was locked, long since pruned
const PRUNED: u128 = 0x5eed;

#[derive(Migration)]
#[migration(group = contacts)]
#[locked(hash = DropLabels::DECLARATION_HASH, after = self::PRUNED)]
pub struct DropLabels {
    labels: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
#[locked(hash = DropTags::DECLARATION_HASH, after = DropLabels::IDENTITY)]
pub struct DropTags {
    tags: Discard<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
#[locked(hash = DropFlags::DECLARATION_HASH, after = DropTags::IDENTITY)]
pub struct DropFlags {
    flags: Discard<RkyvSpace<u32, bool>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    notes: RkyvSpace<u32, String>,
}

/// The oldest two can go, but not the one in the middle
#[derive(Schema)]
#[schema(migrations = [DropLabels, DropFlags])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
