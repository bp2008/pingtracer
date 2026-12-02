//! Storage of ping data: in memory (sessions of hop series) and on disk (.ptrc segment files, the same format the .NET
//! build uses).
//!
//! A Rust "module" is a namespace; `pub mod` makes a submodule visible to the rest of the crate.

pub mod config_data;
pub mod data_file;
pub mod hop_series;
pub mod reader;
pub mod records;
pub mod session;
pub mod writer;
