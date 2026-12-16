#![forbid(unsafe_code)]
//! Pure business rules; no UI, database, HTTP or filesystem adapters.
pub mod catalog;
pub mod dataset_recipe;
pub mod dataset_split;
pub mod dedup;
pub mod editing;
pub mod ingest;
pub mod media;
pub mod metadata;
pub mod review;
pub mod sources;
pub mod tags;
pub mod training;
