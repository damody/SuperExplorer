#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented
    )
)]
//! Typed search parsing, query binding, result merging, and bounded filesystem fallback.
#![allow(
    clippy::must_use_candidate,
    reason = "query constructors and observations are pure values without resource-loss semantics"
)]

mod address;
mod content;
mod engine;
mod listing;
mod local_index;
pub use listing::{ListingEntry, execute_listing_search, search_listing};
mod parser;

pub use address::{AddressParseError, parse_address};
pub use content::{ContentMatch, ContentQuery};
pub use engine::{
    BackendDiagnostic, DedupeStore, FallbackConfig, SearchBatch, SearchHit, SearchMetrics,
    SearchOutcome, SearchRequest, SearchSource, SearchSourceState, matches_path, search_filesystem,
};
pub use local_index::{
    LazyIndex, LazyIndexConfig, default_index_path, matches_entry, matches_name_and_size,
    matches_text,
};
pub use parser::{
    BoundQuery, Comparison, DateValue, Expr, ParseError, PropertyKey, QueryParameter, SizeValue,
    Span, Token, TokenKind, Value, bind_query, parse,
};
