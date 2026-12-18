#![forbid(unsafe_code)]
//! Native credentials, collection SQLite persistence and Danbooru metadata lookup.
pub mod aesthetic_screen;
pub mod agent;
pub mod ai;
pub mod artists;
pub mod catalog;
mod coordination;
pub mod credentials;
pub mod danbooru;
pub mod datasets;
pub mod editing;
pub mod export;
#[cfg(feature = "freeze-diagnostics")]
#[doc(hidden)]
pub mod freeze_diagnostics;
pub mod gelbooru;
pub mod ingest;
pub mod modelscope;
pub mod pixiv;
pub mod providers;
pub mod remote;
pub mod visual;
pub mod volume_budget;
#[cfg(test)]
mod workflow_tests;
pub mod workflows;
