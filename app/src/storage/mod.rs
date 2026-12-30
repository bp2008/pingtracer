//! Storage of ping data: in memory (sessions of hop series, one per graph slot) and on disk (format version 6: see
//! `docs/storage.md`).
//!
//! A Rust "module" is a namespace; `pub mod` makes a submodule visible to the rest of the crate.

pub mod codec;
pub mod config_data;
pub mod convert;
pub mod data_file;
pub mod day_file;
pub mod frame;
pub mod hop_series;
pub mod migrate;
pub mod name_links;
pub mod reader;
pub mod records;
pub mod session;
pub mod stats;
pub mod store;
#[cfg(test)]
mod artificial;
#[cfg(test)]
mod memory_tests;
#[cfg(test)]
mod study;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v4_writer;
pub mod writer;
