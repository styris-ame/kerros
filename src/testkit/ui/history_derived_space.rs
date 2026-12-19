use kerros::{Discard, Migration, Read, RkyvSpace, Schema, SpaceGroup, StoreSpace};

struct IndexV1;

impl kerros::__private::Derivation for IndexV1 {
    const NAME: &'static str = "IndexV1";
    const FINGERPRINT: u128 = 1;
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    index: Read<StoreSpace<u32, kerros::Slice>>,
    notes: Discard<RkyvSpace<u32, String>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    #[space(derived_by = IndexV1)]
    index: StoreSpace<u32, kerros::Slice>,
}

#[derive(Schema)]
#[schema(migrations = [DropNotes])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
