use kerros::{Add, Discard, Migration, Read, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    notes: Discard<RkyvSpace<u32, String>>,
}

/// Still reads the notes `DropNotes` dropped, which the schema rightly no longer declares
#[derive(Migration)]
#[migration(group = contacts)]
pub struct CountNotes {
    notes: Read<RkyvSpace<u32, String>>,
    counts: Add<RkyvSpace<u32, u64>>,
}

impl Migration for CountNotes {
    fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
        Self::New {
            counts: old.notes.map(|_, note| Ok(note.len() as u64)),
        }
    }
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    counts: RkyvSpace<u32, u64>,
}

#[derive(Schema)]
#[schema(migrations = [DropNotes, CountNotes])]
pub struct Spaces {
    contacts: ContactSpaces,
}

fn main() {}
