//! Engine host: the indexer role builds and publishes index artifacts, the search role serves them.
// The shared runtime test support names this crate.
#[cfg(test)]
extern crate self as corfedo_host;
pub mod indexer;
pub mod search;
