use kerros::{Change, Migration, Schema, SpaceGroup, StoreSpace};

struct IndexV1;

impl kerros::__private::Derivation for IndexV1 {
    const NAME: &'static str = "IndexV1";
    const FINGERPRINT: u128 = 1;
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct FixIndex {
    index: Change<StoreSpace<u32, kerros::Slice>, StoreSpace<u32, kerros::Slice>>,
}

impl Migration for FixIndex {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            index: old.index.map(|_, row| Ok(row)),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    #[space(derived_by = IndexV1)]
    index: StoreSpace<u32, kerros::Slice>,
}

#[derive(Schema)]
#[schema(migrations = [FixIndex])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
