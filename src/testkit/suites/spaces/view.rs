//! `#[spaces(view(...))]`: the view of every field where its predicate holds, whatever each field's visibility, and
//! nothing generated where it doesn't, or without it
//!
//! A group whose derive generates nothing here has its own `spaces()` and `{Group}Spaces`, which would clash with
//! anything generated. Calling `spaces()` where the predicate is false fails to compile (`src/testkit/ui`).

use anyhow::Result;
use kerros::prelude::*;
use kerros::testkit::TempStore;
use kerros::testkit::world::Solo;
use kerros::{NoTx, RkyvSpace};

mod store {
    use kerros::{Flag, OptimisticWriteTx, RkyvSpace, SpaceGroup};

    /// A store whose spaces only its methods write, but for the view
    #[derive(SpaceGroup)]
    #[spaces(view(feature = "testkit"))]
    pub struct Contacts {
        names: RkyvSpace<u32, String>,
        pub(crate) notes: RkyvSpace<u32, String>,
        pub seen: Flag,
    }

    impl Contacts {
        pub fn add(&self, tx: &mut OptimisticWriteTx, id: u32, name: &str) -> anyhow::Result<()> {
            kerros::WriteSpace::insert(&self.names, tx, id, name.to_owned())?;
            kerros::WriteSpace::insert(&self.notes, tx, id, format!("Added {name}"))?;
            self.seen.set(tx)
        }
    }

    /// A group with a view whose predicate never holds
    #[derive(SpaceGroup)]
    #[spaces(view(any()))]
    pub struct Hidden {
        names: RkyvSpace<u32, String>,
    }

    pub struct HiddenSpaces;

    impl Hidden {
        pub fn spaces(&self) -> HiddenSpaces {
            let _ = &self.names;
            HiddenSpaces
        }
    }

    /// A group without a view
    #[derive(SpaceGroup)]
    pub struct Plain {
        names: RkyvSpace<u32, String>,
    }

    pub struct PlainSpaces;

    impl Plain {
        pub fn spaces(&self) -> PlainSpaces {
            let _ = &self.names;
            PlainSpaces
        }
    }
}

#[test]
fn the_view_reaches_every_field_whatever_its_visibility() -> Result<()> {
    TempStore::new()?.with::<Solo<store::Contacts>, _>(|database| {
        let mut tx = database.write_tx()?;
        database.test.add(&mut tx, 1, "Ada")?;
        tx.commit()??;

        let spaces: store::ContactsSpaces<'_> = database.test.spaces();
        let names: &RkyvSpace<u32, String> = spaces.names;
        assert_eq!(names.get(&NoTx, 1)?.as_deref().map(|name| name.as_str()), Some("Ada"));
        assert_eq!(spaces.notes.get(&NoTx, 1)?.as_deref().map(|note| note.as_str()), Some("Added Ada"));
        assert!(spaces.seen.is_set(&NoTx)?);
        Ok(())
    })
}

#[test]
fn nothing_is_generated_where_the_predicate_is_false_or_without_a_view() -> Result<()> {
    TempStore::new()?.with::<Solo<store::Hidden>, _>(|database| {
        let store::HiddenSpaces = database.test.spaces();
        Ok(())
    })?;
    TempStore::new()?.with::<Solo<store::Plain>, _>(|database| {
        let store::PlainSpaces = database.test.spaces();
        Ok(())
    })
}
