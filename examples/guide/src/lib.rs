//! The code shown in the user guide.
//!
//! Each module holds the code for one page of `docs/src`, which includes it by
//! its `ANCHOR` comments. Everything here is compiled and tested in CI, so the
//! guide can't fall behind the library.

#![cfg(test)] // nothing here is a library
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

pub mod bank;
pub mod commands;
pub mod custom_filters;
pub mod custom_stores;
pub mod event_versioning;
pub mod manual_implementations;
pub mod optimistic_concurrency;
pub mod postgresql;
pub mod projections;
pub mod reactors;
pub mod read_your_writes;
pub mod snapshots;
pub mod sql_read_models;
pub mod subscriptions;
pub mod testing;
