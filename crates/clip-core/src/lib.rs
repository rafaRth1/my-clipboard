//! Shared clipboard history model: content classification and the SQLite store.

pub mod kind;
pub mod store;

pub use kind::Kind;
pub use store::{Entry, EntrySummary, Filter, Store};
