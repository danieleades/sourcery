//! Core traits and types for the Sourcery event-sourcing library.
//!
//! This crate provides the foundational abstractions for event sourcing:
//!
//! - [`aggregate`] - Command-side primitives (`Aggregate`, `Apply`, `Handle`)
//! - [`projection`] - Read-side primitives (`Projection`, `ApplyProjection`,
//!   `EventContext`, `Filters`)
//! - [`repository`] - Command execution and aggregate lifecycle (`Repository`)
//! - [`snapshot`] - Snapshot storage abstraction (`Store`)
//! - [`event`] - Event traits (`DomainEvent`, `Kind`, `Decode`), the event
//!   persistence abstraction (`Store`), the types it uses, and an in-memory
//!   store
//!
//! # Example
//!
//! ```
//! use sourcery_core::{event::inmemory, repository::Repository};
//!
//! // Create an in-memory store and repository
//! let store: inmemory::Store<String, ()> = inmemory::Store::new();
//! let repo = Repository::new(store);
//! ```
//!
//! Most users should depend on the [`sourcery`](https://docs.rs/sourcery) crate,
//! which re-exports these types with a cleaner API surface.

pub mod aggregate;
pub mod command;
pub mod event;
pub mod key;
pub mod projection;
pub mod reactor;
pub mod repository;
pub mod snapshot;
pub mod subscription;

// Test utilities module: public when feature enabled, internal for crate tests
#[cfg(feature = "test-util")]
pub mod test;

#[cfg(all(test, not(feature = "test-util")))]
pub(crate) mod test;
