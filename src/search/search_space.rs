//! Search spaces, full-text indexes of documents under `K` keys.

use std::collections::BTreeSet;
use std::marker::PhantomData;

use anyhow::Result;
use derive_where::derive_where;
use fjall::{OptimisticWriteTx, Slice};
use migrateable::HashedTypeDef;

use crate::database::{SpaceGroup, StageSpace};
use crate::key_slice::ToKeySlice;
use crate::placement::Placement;
use crate::space_type::{Declared, SpaceKind, SpaceType};
use crate::store_key::SpaceKey;
use crate::{KeySource, Readable};

use super::index::{Index, Visible, named_parts};
use super::query::parse_query;
use super::tokenizer::DEFAULT_MIN_TOKEN_LENGTH;

/// Full-text index of documents under `K` keys
#[derive_where(Clone)]
pub struct SearchSpace<K> {
    index: Index,
    min_token_length: usize,
    _marker: PhantomData<fn() -> K>,
}

impl<K: HashedTypeDef> SpaceType for SearchSpace<K> {
    const KIND: SpaceKind = SpaceKind::Search;
    const TYPE_HASHES: &'static [u128] = &[K::TYPE_HASH];
}

impl<K: KeySource<K> + HashedTypeDef> StageSpace for SearchSpace<K> {
    type Options = ();

    /// Opens the two shared parts, `{name}.postings` and `{name}.documents`, which Overseer shows under `name`.
    fn stage(group: &mut SpaceGroup, name: &str, (): ()) -> Result<Self> {
        let full_name = group.claim(name)?;
        let declared = Declared::of::<Self>();
        let postings = group.open_space(&format!("{full_name}.postings"), Placement::Shared, &declared)?;
        let documents = group.open_space(&format!("{full_name}.documents"), Placement::Shared, &declared)?;
        #[cfg(feature = "overseer")]
        group.register_hidden(name, &[&postings, &documents])?;
        let database = group.database().clone();
        Ok(Self {
            index: Index {
                postings,
                documents,
                database,
            },
            min_token_length: DEFAULT_MIN_TOKEN_LENGTH,
            _marker: PhantomData,
        })
    }
}

impl<K: KeySource<K>> SearchSpace<K> {
    /// Sets the minimum lemma length in bytes. Defaults to [`DEFAULT_MIN_TOKEN_LENGTH`].
    pub fn min_token_length(mut self, length: usize) -> Self {
        self.min_token_length = length;
        self
    }

    /// Indexes `content` as `doc_id`'s document, replacing what it held, and writes only the changed postings.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if `doc_id` encodes to 64 KiB or more.
    pub fn index_document(&self, tx: &mut OptimisticWriteTx, doc_id: impl ToKeySlice<K>, content: &str) -> Result<()> {
        self.index.index(tx, doc_id.to_slice().as_ref(), &[(&[], content)], self.min_token_length)
    }

    /// Indexes `content` and the named `parts` as `doc_id`'s document, replacing what it held.
    ///
    /// [`search_visible`](Self::search_visible) counts a part only where it is visible.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, if `doc_id` encodes to 64 KiB or more, or if a part's name is empty or
    /// repeated.
    pub fn index_parts<P, T, S>(
        &self,
        tx: &mut OptimisticWriteTx,
        doc_id: impl ToKeySlice<K>,
        content: &str,
        parts: impl IntoIterator<Item = (T, S)>,
    ) -> Result<()>
    where
        P: KeySource<P>,
        T: ToKeySlice<P>,
        S: AsRef<str>,
    {
        let parts: Vec<(Slice, S)> = parts.into_iter().map(|(part, text)| (part.to_slice(), text)).collect();
        let parts = named_parts(content, &parts)?;
        self.index.index(tx, doc_id.to_slice().as_ref(), &parts, self.min_token_length)
    }

    /// Removes `doc_id`'s document.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs, or if `doc_id` encodes to 64 KiB or more.
    pub fn remove_document(&self, tx: &mut OptimisticWriteTx, doc_id: impl ToKeySlice<K>) -> Result<()> {
        self.index.remove(tx, doc_id.to_slice().as_ref())
    }

    /// Returns the keys of every document matching `query`, best first, as [`parse_query`] parses it.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    pub fn search(&self, tx: &impl Readable, query: &str) -> Result<Vec<SpaceKey<K>>> {
        self.search_parts(tx, query, &mut |_, _| true)
    }

    /// Searches like [`search`](Self::search), counting a document's named parts only where `visible` returns `true`.
    ///
    /// A document is matched and ranked as if it held only its main content and visible parts.
    ///
    /// # Errors
    ///
    /// Will return `Err` if an IO error occurs.
    ///
    /// # Panics
    ///
    /// Panics if a stored document or part key doesn't decode.
    pub fn search_visible<P: KeySource<P>>(
        &self,
        tx: &impl Readable,
        query: &str,
        mut visible: impl FnMut(K::GetType<'_>, P::GetType<'_>) -> bool,
    ) -> Result<Vec<SpaceKey<K>>> {
        self.search_parts(tx, query, &mut |doc, part| visible(K::decode(doc), P::decode(part)))
    }

    fn search_parts(&self, tx: &impl Readable, query: &str, visible: &mut Visible) -> Result<Vec<SpaceKey<K>>> {
        let parsed = parse_query(query, self.min_token_length);
        let ids = self.index.search_scored(tx, &parsed.required, &parsed.optional, &parsed.negative, visible)?;
        Ok(ids.into_iter().map(SpaceKey::new).collect())
    }

    /// Returns the lemmas of `query` to highlight in its results, as this space tokenizes them.
    pub fn highlight_terms(&self, query: &str) -> BTreeSet<String> {
        parse_query(query, self.min_token_length).highlight_lemmas()
    }
}
