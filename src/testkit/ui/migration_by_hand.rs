use kerros::{Frozen, Lock, MigrationDecl, MigrationSpaces, RkyvSpace};

/// Declares nothing while its builder would read a space, which the history check couldn't see
pub struct ByHand;

pub struct ByHandOld {
    pub notes: Frozen<RkyvSpace<u32, String>>,
}

impl MigrationSpaces for ByHand {
    const DECLARATION: MigrationDecl = MigrationDecl {
        name: "ByHand",
        path: "ByHand",
        group: None,
        ops: &[],
        hash: 0,
        lock: Lock::Unlocked,
    };
    type Old = ByHandOld;
    type New<'a> = ();
}

fn main() {}
