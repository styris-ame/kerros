use kerros::{Discard, Lock, Migration, MigrationDecl, MigrationSpaces, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropNotes {
    notes: Discard<RkyvSpace<u32, String>>,
}

/// The derive refuses a space named twice, so this declaration is written by hand, reaching past the derive
pub struct DropNotesTwice;

impl kerros::__private::DerivedMigration for DropNotesTwice {}

impl MigrationSpaces for DropNotesTwice {
    const DECLARATION: MigrationDecl = MigrationDecl {
        name: "DropNotesTwice",
        path: "DropNotesTwice",
        group: Some("contacts"),
        ops: &[DropNotes::DECLARATION.ops[0], DropNotes::DECLARATION.ops[0]],
        hash: 0,
        lock: Lock::Unlocked,
    };
    type Old = ();
    type New<'a> = ();
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    labels: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [DropNotes, DropNotesTwice])]
pub struct Spaces {
    contacts: ContactSpaces,
}

impl kerros::__private::MigrationTargets for DropNotesTwice {
    fn freeze(_: &kerros::__private::OldSpaces) {}

    fn targets<'a>(_: &'a (), _: ()) -> Vec<kerros::__private::Target<'a>> {
        Vec::new()
    }
}

impl Migration for DropNotesTwice {
    fn build<'a>(_: &'a ()) {}
}

fn main() {}
