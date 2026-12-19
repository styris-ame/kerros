//! Tokenizers of indexed text and queries.

use std::collections::{BTreeMap, BTreeSet};

use charabia::Tokenize;
use migrateable::derivation_part;

/// Minimum lemma length in bytes of a new search space
#[derivation_part]
pub const DEFAULT_MIN_TOKEN_LENGTH: usize = 3;

/// Returns the distinct lemmas of `text`'s words, ignoring case and accents, dropping any shorter than `min_length`
/// bytes.
pub fn tokenize(text: &str, min_length: usize) -> BTreeSet<String> {
    text.tokenize()
        .filter(|token| token.is_word())
        .map(|token| token.lemma().to_string())
        .filter(|lemma| lemma.len() >= min_length)
        .collect()
}

/// Returns each lemma of `text` like [`tokenize`], with its count, saturating at `u32::MAX`.
pub fn tokenize_counts(text: &str, min_length: usize) -> BTreeMap<String, u32> {
    let mut counts = BTreeMap::new();
    for token in text.tokenize().filter(|token| token.is_word()) {
        let lemma = token.lemma();
        if lemma.len() < min_length {
            continue;
        }
        let entry = counts.entry(lemma.to_string()).or_insert(0u32);
        *entry = entry.saturating_add(1);
    }
    counts
}

/// Returns each lemma of `text` like [`tokenize`], with its ascending positions among the kept words.
///
/// Documents are indexed by it. A derivation of a search space names it and [`DEFAULT_MIN_TOKEN_LENGTH`] as parts.
#[derivation_part]
pub fn tokenize_positions(text: &str, min_length: usize) -> BTreeMap<String, Vec<u32>> {
    let mut positions: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut index = 0u32;
    for token in text.tokenize().filter(|token| token.is_word()) {
        let lemma = token.lemma();
        if lemma.len() < min_length {
            continue;
        }
        positions.entry(lemma.to_string()).or_default().push(index);
        index = index.saturating_add(1);
    }
    positions
}

/// Word of a text, with its lemma
pub struct WordSpan {
    /// Byte offset of the word's start
    pub byte_start: usize,
    /// Byte offset of the word's end
    pub byte_end: usize,
    /// Lemma of the word
    pub lemma: String,
}

/// Returns every word of `text` with its byte span and lemma, short words included.
pub fn tokenize_spans(text: &str) -> Vec<WordSpan> {
    text.tokenize()
        .filter(|token| token.is_word())
        .map(|token| WordSpan {
            byte_start: token.byte_start,
            byte_end: token.byte_end,
            lemma: token.lemma().to_string(),
        })
        .collect()
}
