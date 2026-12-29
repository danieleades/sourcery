#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "test-util")]
pub use sourcery_core::test;
pub use sourcery_core::{
    aggregate::{Aggregate, Apply, Create, Created, Handle, HandleCreate},
    command, event,
    event::DomainEvent,
    key::StorageKey,
    projection,
    projection::{ApplyProjection, EventContext, Filters, Projection},
    reactor,
    reactor::{React, ReactError, ReactFilters, Reactor},
    repository,
    repository::Repository,
    subscription,
};
// Re-export proc macro derives so consumers only depend on `sourcery`.
pub use sourcery_macros::{Aggregate, DomainEvent, Projection};

/// Event-store interfaces and built-in store implementations.
pub mod store {
    pub use sourcery_core::{
        concurrency::ConcurrencyConflict,
        store::{
            CommitError, Committed, EventFilter, EventStore, NonEmpty, OptimisticCommitError,
            StoredEvent, Uuid,
        },
    };

    #[cfg(feature = "postgres")]
    #[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
    pub mod postgres {
        pub use sourcery_postgres::{
            Error, Store,
            subscription::{CheckpointStore, Watermark},
        };
    }

    pub use sourcery_core::store::inmemory;
}

/// Snapshot interfaces and built-in snapshot store implementations.
pub mod snapshot {

    pub use sourcery_core::snapshot::{NoSnapshots, Policy, Snapshot, SnapshotStore, inmemory};

    #[cfg(feature = "postgres")]
    #[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
    pub mod postgres {
        pub use sourcery_postgres::snapshot::{Error, Store};
    }
}
