//! Only `migrateable lock` writes real locks, so the history tests stand these in for them: `$name` is `$migration`
//! locked after `$after`, and runs as it does. Only the derive should implement `MigrationSpaces`, so this reaches past
//! it.

macro_rules! locked {
    ($name:ident = $migration:ty, after = $after:expr) => {
        pub struct $name;

        impl kerros::__private::DerivedMigration for $name {}

        impl kerros::MigrationSpaces for $name {
            const DECLARATION: kerros::MigrationDecl = kerros::MigrationDecl {
                name: stringify!($name),
                path: concat!(module_path!(), "::", stringify!($name)),
                lock: kerros::Lock::Locked {
                    hash: <$migration as kerros::MigrationSpaces>::DECLARATION.hash,
                    after: $after,
                },
                ..<$migration as kerros::MigrationSpaces>::DECLARATION
            };
            type Old = <$migration as kerros::MigrationSpaces>::Old;
            type New<'a> = <$migration as kerros::MigrationSpaces>::New<'a>;
        }

        impl kerros::__private::MigrationTargets for $name {
            fn freeze(spaces: &kerros::__private::OldSpaces) -> Self::Old {
                <$migration as kerros::__private::MigrationTargets>::freeze(spaces)
            }

            fn targets<'a>(old: &'a Self::Old, new: Self::New<'a>) -> Vec<kerros::__private::Target<'a>> {
                <$migration as kerros::__private::MigrationTargets>::targets(old, new)
            }
        }

        impl kerros::Migration for $name {
            fn build<'a>(old: &'a Self::Old) -> Self::New<'a> {
                <$migration as kerros::Migration>::build(old)
            }
        }
    };
}

/// The identity of the locked migration `$migration`
#[allow(unused_macros)]
macro_rules! identity {
    ($migration:ty) => {
        <$migration as kerros::MigrationSpaces>::DECLARATION.identity(None)
    };
}
