// A history the size of a large app's: 300 spaces in 30 groups, and 40 migrations over the first 10 groups. The
// history_scale suite compiles it in the testkit and times it as an app's crate.

use kerros::{Change, Migration, Read, RkyvSpace, Schema, SpaceGroup};

#[derive(SpaceGroup)]
pub struct Group {
    pub s0: RkyvSpace<u32, u64>,
    pub s1: RkyvSpace<u32, u64>,
    pub s2: RkyvSpace<u32, u64>,
    pub s3: RkyvSpace<u32, u64>,
    pub s4: RkyvSpace<u32, u32>,
    pub s5: RkyvSpace<u32, u32>,
    pub s6: RkyvSpace<u32, u32>,
    pub s7: RkyvSpace<u32, u32>,
    pub s8: RkyvSpace<u32, u32>,
    pub s9: RkyvSpace<u32, u32>,
}

/// In each of `$migrated`, four migrations that each widen a space and read two others, and the schema of them all
macro_rules! history {
    ($($migrated:ident)*; $($other:ident)*) => {
        $(pub mod $migrated {
            use super::*;

            history!(@widen $migrated, WidenS0, s0);
            history!(@widen $migrated, WidenS1, s1);
            history!(@widen $migrated, WidenS2, s2);
            history!(@widen $migrated, WidenS3, s3);
        })*

        #[derive(Schema)]
        #[schema(migrations = [$($migrated::WidenS0, $migrated::WidenS1, $migrated::WidenS2, $migrated::WidenS3,)*])]
        pub struct Spaces {
            $(pub $migrated: Group,)*
            $(pub $other: Group,)*
        }
    };
    (@widen $group:ident, $name:ident, $space:ident) => {
        #[derive(Migration)]
        #[migration(group = $group)]
        pub struct $name {
            #[migration(via = From)]
            $space: Change<RkyvSpace<u32, u32>, RkyvSpace<u32, u64>>,
            s8: Read<RkyvSpace<u32, u32>>,
            s9: Read<RkyvSpace<u32, u32>>,
        }
    };
}

history!(
    g00 g01 g02 g03 g04 g05 g06 g07 g08 g09;
    g10 g11 g12 g13 g14 g15 g16 g17 g18 g19 g20 g21 g22 g23 g24 g25 g26 g27 g28 g29
);
