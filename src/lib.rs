#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "test-util")]
pub use sourcery_core::test;
pub use sourcery_core::{
    aggregate::{Aggregate, Apply, Create, Created, Handle, HandleCreate},
    event::DomainEvent,
    key::StorageKey,
    projection::{ApplyProjection, EventContext, Projection},
    reactor::{React, Reactor},
    repository::Repository,
};
// Re-export proc macro derives so consumers only depend on `sourcery`.
pub use sourcery_macros::{Aggregate, DomainEvent, Projection};

// Each item has one path: anything exported above is left out of its module.

/// Options for running commands.
///
/// [`Repository`]'s `create`, `update` and `upsert` return a
/// [`Builder`](command::Builder).
///
/// Set any options, then pass the command to [`execute`](command::Builder::execute):
///
/// ```ignore
/// let token = repo
///     .update::<Account>(&id, &metadata)
///     .retry_conflicts(3)
///     .tracked()
///     .execute(&Deposit { amount: 100 })
///     .await?;
/// ```
pub mod command {
    pub use sourcery_core::command::{
        Builder, CommandFor, Create, CreateError, Operation, Update, UpdateError, Upsert,
        UpsertError,
    };
}

/// Storing events, and reading them back.
///
/// Use a built-in store, or implement [`Store`](event::Store) for your own
/// database.
///
/// ```text
/// DomainEvent ──commit_events()──▶ Database
///                                     │
///                               load_events()
///                                     ▼
/// DomainEvent ◀──decode_event()─── Envelope
/// ```
pub mod event {
    pub use sourcery_core::event::{
        CommitError, Committed, ConcurrencyConflict, Decode, DecodeError, Envelope, Filter, Kind,
        NonEmpty, OptimisticCommitError, Store, Uuid, inmemory,
    };

    #[cfg(feature = "postgres")]
    #[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
    pub mod postgres {
        pub use sourcery_postgres::{
            Error, Store,
            subscription::{NOTIFY_CHANNEL, Watermark},
        };
    }
}

/// Choosing the events for a projection.
pub mod projection {
    pub use sourcery_core::projection::{Error, Filters};
}

/// Write-side event reactors.
///
/// A reactor consumes the same checkpointed event stream as a projection
/// subscription, but performs side effects instead of folding a read model.
/// With a checkpoint store configured, delivery is at-least-once with resume.
pub mod reactor {
    pub use sourcery_core::reactor::{
        Builder, Error, Failure, Filters, RetryPolicy, Running, StartError,
    };
}

/// Push-based projection subscriptions.
///
/// This module provides continuous event subscriptions that keep projections
/// up-to-date as events are committed. Unlike [`Repository::load_projection`],
/// which rebuilds a projection from scratch on each call, subscriptions
/// maintain an in-memory projection that updates in real time.
///
/// # Overview
///
/// A subscription:
/// 1. Replays historical events (catch-up phase)
/// 2. Transitions to processing live events as they are committed
/// 3. Maintains the live projection, readable via
///    [`current`](subscription::Running::current), with each subsequent update
///    available through the opt-in stream from
///    [`updates`](subscription::Running::updates)
///
/// # Example
///
/// ```ignore
/// let subscription = repository
///     .subscribe::<Dashboard>(())
///     .start()
///     .await?;
///
/// // Read your own write: await the write's token, then read the live model.
/// let token = repository
///     .update::<Account>(&id, &metadata).tracked()
///     .execute(&deposit)
///     .await?;
/// let dashboard = subscription.read_after(token).await?;
/// println!("{dashboard:?}");
///
/// // Later, shut down gracefully
/// subscription.stop().await?;
/// ```
pub mod subscription {
    pub use sourcery_core::subscription::{
        Builder, Checkpointed, CheckpointedEvents, ConsistencyToken, Delivery, Error, Running,
        Store, WaitError,
    };
}

/// Snapshot interfaces and built-in snapshot store implementations.
pub mod snapshot {
    pub use sourcery_core::snapshot::{
        Disabled, Enabled, Key, Policy, Revision, Snapshot, Store, inmemory,
    };

    #[cfg(feature = "postgres")]
    #[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
    pub mod postgres {
        pub use sourcery_postgres::snapshot::{Error, Store, migrate};
    }
}
