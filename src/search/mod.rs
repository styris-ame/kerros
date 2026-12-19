//! Full-text search spaces.

pub mod index;
pub mod query;
pub mod search_space;
pub mod tokenizer;

pub use query::{ParsedQuery, parse_query};
pub use search_space::SearchSpace;
pub use tokenizer::{DEFAULT_MIN_TOKEN_LENGTH, WordSpan, tokenize, tokenize_spans};
