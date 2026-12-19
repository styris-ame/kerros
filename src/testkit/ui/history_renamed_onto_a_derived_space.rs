use kerros::{Migration, Rename, Schema, SpaceGroup, StoreSpace};

struct IndexV1;

impl kerros::__private::Derivation for IndexV1 {
    const NAME: &'static str = "IndexV1";
    const FINGERPRINT: u128 = 1;
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameNames {
    #[migration(to = "index")]
    names: Rename<StoreSpace<u32, kerros::Slice>>,
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    #[space(derived_by = IndexV1)]
    index: StoreSpace<u32, kerros::Slice>,
}

#[derive(Schema)]
#[schema(migrations = [RenameNames])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
