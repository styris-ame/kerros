use kerros::{Discard, Lock, Migration, MigrationDecl, MigrationSpaces, Rename, RkyvSpace, Schema, SpaceGroup};

#[derive(Migration)]
#[migration(group = contacts)]
pub struct RenameOrgs {
    #[migration(to = "organizations")]
    orgs: Rename<RkyvSpace<u32, String>>,
}

#[derive(Migration)]
#[migration(group = contacts)]
pub struct DropOrganizations {
    organizations: Discard<RkyvSpace<u32, String>>,
}

/// The derive refuses a `to` that another field names, so this declaration is written by hand, reaching past the
/// derive
pub struct RenameOntoADroppedSpace;

impl kerros::__private::DerivedMigration for RenameOntoADroppedSpace {}

impl MigrationSpaces for RenameOntoADroppedSpace {
    const DECLARATION: MigrationDecl = MigrationDecl {
        name: "RenameOntoADroppedSpace",
        path: "RenameOntoADroppedSpace",
        group: Some("contacts"),
        ops: &[DropOrganizations::DECLARATION.ops[0], RenameOrgs::DECLARATION.ops[0]],
        hash: 0,
        lock: Lock::Unlocked,
    };
    type Old = ();
    type New<'a> = ();
}

#[derive(SpaceGroup)]
pub struct ContactSpaces {
    organizations: RkyvSpace<u32, String>,
}

#[derive(Schema)]
#[schema(migrations = [RenameOntoADroppedSpace])]
pub struct Spaces {
    contacts: ContactSpaces,
}

impl kerros::__private::MigrationTargets for RenameOntoADroppedSpace {
    fn freeze(_: &kerros::__private::OldSpaces) {}

    fn targets<'a>(_: &'a (), _: ()) -> Vec<kerros::__private::Target<'a>> {
        Vec::new()
    }
}

impl Migration for RenameOntoADroppedSpace {
    fn build<'a>(_: &'a ()) {}
}

fn main() {}
