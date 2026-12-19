//! Search query parsing.

use std::collections::BTreeSet;

use super::tokenizer::tokenize;

/// Search query of required, optional and negative clauses, each a set of lemmas that must all match
///
/// A document must match every required clause, or one optional clause if there is no required one. Optional clauses
/// raise the score. A document matching a negative clause is excluded.
pub struct ParsedQuery {
    /// Clauses every match satisfies
    pub required: Vec<Vec<String>>,
    /// Clauses that raise the score
    pub optional: Vec<Vec<String>>,
    /// Clauses that exclude a document
    pub negative: Vec<Vec<String>>,
}

impl ParsedQuery {
    /// Returns the lemmas of every required and optional clause.
    pub fn highlight_lemmas(&self) -> BTreeSet<String> {
        self.required.iter().chain(&self.optional).flatten().cloned().collect()
    }

    /// Returns `true` if the query has no required or optional clause, and matches nothing.
    pub fn is_empty(&self) -> bool {
        self.required.is_empty() && self.optional.is_empty()
    }
}

/// Which bucket a clause lands in, chosen by its single leading marker.
enum Kind {
    Required,
    Optional,
    Negative,
}

/// Parses `query`, dropping lemmas shorter than `min_token_length` bytes.
///
/// Each word or `"quoted phrase"` is a clause, negated by a leading `-` or `!` and made optional by a leading `?`.
pub fn parse_query(query: &str, min_token_length: usize) -> ParsedQuery {
    let mut required = Vec::new();
    let mut optional = Vec::new();
    let mut negative = Vec::new();
    let mut chars = query.chars().peekable();

    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }

        let kind = match c {
            '-' | '!' => {
                chars.next();
                Kind::Negative
            }
            '?' => {
                chars.next();
                Kind::Optional
            }
            _ => Kind::Required,
        };

        let text = if chars.peek() == Some(&'"') {
            chars.next();
            let mut phrase = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                phrase.push(c);
            }
            phrase
        } else {
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                word.push(c);
                chars.next();
            }
            word
        };

        let lemmas: Vec<String> = tokenize(&text, min_token_length).into_iter().collect();
        if lemmas.is_empty() {
            continue;
        }
        match kind {
            Kind::Required => required.push(lemmas),
            Kind::Optional => optional.push(lemmas),
            Kind::Negative => negative.push(lemmas),
        }
    }

    ParsedQuery {
        required,
        optional,
        negative,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_query;

    fn clause(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn bare_words_are_separate_required_clauses() {
        let parsed = parse_query("apple banana", 3);
        assert_eq!(parsed.required, vec![clause(&["apple"]), clause(&["banana"])]);
        assert!(parsed.optional.is_empty());
        assert!(parsed.negative.is_empty());
    }

    #[test]
    fn quoted_phrase_is_one_anded_required_clause() {
        // Lemmas within a clause are sorted (BTreeSet) so order is deterministic.
        let parsed = parse_query("\"red fox\"", 3);
        assert_eq!(parsed.required, vec![clause(&["fox", "red"])]);
    }

    #[test]
    fn leading_question_mark_makes_word_and_quote_optional() {
        let parsed = parse_query("?maybe ?\"red fox\"", 3);
        assert!(parsed.required.is_empty());
        assert_eq!(parsed.optional, vec![clause(&["maybe"]), clause(&["fox", "red"])]);
    }

    #[test]
    fn leading_dash_negates_word_and_quote() {
        let parsed = parse_query("-bad -\"new york\"", 3);
        assert!(parsed.required.is_empty());
        assert_eq!(parsed.negative, vec![clause(&["bad"]), clause(&["new", "york"])]);
    }

    #[test]
    fn mixed_query_buckets_each_item() {
        let parsed = parse_query("apple ?maybe -bad \"red fox\"", 3);
        assert_eq!(parsed.required, vec![clause(&["apple"]), clause(&["fox", "red"])]);
        assert_eq!(parsed.optional, vec![clause(&["maybe"])]);
        assert_eq!(parsed.negative, vec![clause(&["bad"])]);
    }

    #[test]
    fn short_tokens_are_dropped() {
        let parsed = parse_query("a apple ?b", 3);
        assert_eq!(parsed.required, vec![clause(&["apple"])]);
        assert!(parsed.optional.is_empty());
    }
}
