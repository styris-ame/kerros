//! Held blob variants named by `const`s, found by name by every method that takes one, and a name the space doesn't
//! have refused

use anyhow::Result;
use kerros::testkit::TempStore;
use kerros::testkit::world::{Solo, chunks};
use kerros::{BlobWriteTx, ChunkSize, HeldBlobOptions, HeldBlobSpace, NoTx, SpaceGroup, Variant};

const ORIGINAL: Variant = Variant::new("original");
const PREVIEW: Variant = Variant::new("preview");

#[derive(SpaceGroup)]
struct Files {
    #[space(options = HeldBlobOptions { blobs: vec![ORIGINAL, PREVIEW], chunks: chunks() })]
    files: HeldBlobSpace<u32, u32, u8>,
}

/// Every byte of `variant` of the blob `key`, if it exists
fn read(files: &HeldBlobSpace<u32, u32, u8>, key: u32, variant: Variant) -> Result<Option<Vec<u8>>> {
    let Some(reader) = files.reader(&NoTx, key, variant)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    for chunk in reader {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(Some(bytes))
}

#[test]
fn every_method_finds_a_variant_by_its_name() -> Result<()> {
    let store = TempStore::new()?;
    store.with::<Solo<Files>, _>(|database| {
        let files = &database.test.files;
        let original = files.stage(ORIGINAL, b"original", ChunkSize::MIN)?;
        let mut writer = files.writer(PREVIEW, ChunkSize::MIN)?;
        writer.write(b"pre")?;
        writer.write(b"view")?;
        let preview = writer.finalize()?;
        let mut tx = BlobWriteTx::new(database.write_tx()?);
        assert!(files.commit_held(&mut tx, 1, &[&original, &preview], 10, 0)?);
        tx.commit()??;

        let mut partial = files.start_partial(Variant::new("original"), ChunkSize::MIN)?;
        assert!(files.append_partial(&mut partial, b"second")?);
        let second = files.finish_partial(partial)?.expect("the partial blob is this space's");
        let mut tx = BlobWriteTx::new(database.write_tx()?);
        assert!(files.commit_held(&mut tx, 2, &[&second], 10, 0)?);
        tx.commit()??;

        assert_eq!(read(files, 1, ORIGINAL)?.as_deref(), Some(&b"original"[..]));
        assert_eq!(read(files, 1, Variant::new("preview"))?.as_deref(), Some(&b"preview"[..]), "a name made at runtime");
        assert_eq!(files.size_of(&NoTx, 1, PREVIEW)?, Some(7));
        assert_eq!(read(files, 2, ORIGINAL)?.as_deref(), Some(&b"second"[..]));
        assert_eq!(files.size_of(&NoTx, 2, PREVIEW)?, None, "the second blob has no preview");
        Ok(())
    })?;

    let spaces = store.raw()?.meta()?.spaces;
    let parts: Vec<&str> = spaces.keys().map(String::as_str).filter(|name| name.starts_with("test/files.")).collect();
    let named = |variant: &str| parts.iter().any(|part| part.starts_with(&format!("test/files.{variant}")));
    assert!(named("original") && named("preview"), "the variants' parts are named after them: {parts:?}");
    Ok(())
}

#[test]
fn a_variant_the_space_doesn_t_have_is_refused_by_every_method_naming_it() -> Result<()> {
    TempStore::new()?.with::<Solo<Files>, _>(|database| {
        let files = &database.test.files;
        let thumbnail = Variant::new("thumbnail");
        let refusal = "`thumbnail` isn't one of this held blob space's variants";
        let errors = [
            files.stage(thumbnail, b"bytes", ChunkSize::MIN).err(),
            files.writer(thumbnail, ChunkSize::MIN).err(),
            files.start_partial(thumbnail, ChunkSize::MIN).err(),
            files.reader(&NoTx, 1, thumbnail).err(),
            files.size_of(&NoTx, 1, thumbnail).err(),
        ];
        for error in errors {
            assert_eq!(error.map(|error| format!("{error:#}")).as_deref(), Some(refusal));
        }
        Ok(())
    })
}
