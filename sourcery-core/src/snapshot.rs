//! Snapshot support for optimised aggregate loading.
//!
//! Snapshots persist aggregate state at a point in time, reducing the number of
//! events that need to be replayed when loading an aggregate. This module
//! provides:
//!
//! - [`Snapshot`] - Point-in-time aggregate state
//! - [`Store`] - Trait for snapshot persistence: *how* to save
//! - [`Policy`] - *When* to save
//! - [`Enabled`] and [`Disabled`] - Whether a
//!   [`Repository`](crate::repository::Repository) has snapshots
//! - [`inmemory`] - In-memory reference implementation

use std::convert::Infallible;

use serde::{Serialize, de::DeserializeOwned};

pub mod inmemory;

/// Point-in-time snapshot of aggregate state.
///
/// The `position` field indicates the event stream position when this snapshot
/// was taken. When loading an aggregate, only events after this position need
/// to be replayed.
///
/// Schema evolution is handled at the serialisation layer (e.g., via
/// `serde_evolve`), so no version field is needed here.
///
/// # Type Parameters
///
/// - `Pos`: The position type used by the event store (e.g., `u64`, `i64`,
///   etc.)
/// - `Data`: The snapshot payload type.
#[derive(Clone, Debug)]
pub struct Snapshot<Pos, Data> {
    /// Event position when this snapshot was taken.
    pub position: Pos,
    /// Snapshot payload.
    pub data: Data,
}

/// When to save a snapshot.
///
/// Passed alongside a [`Store`], so one store can serve several uses at
/// different cadences.
///
/// A subscription or reactor also saves when it is stopped, so that it carries
/// on from there when it starts again. Only [`Never`](Self::Never) prevents
/// that.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Policy {
    /// Save whenever there are new events: after every command, or after every
    /// event in a subscription or reactor.
    Always,
    /// Save once at least this many events have accumulated since the last
    /// snapshot.
    ///
    /// Start at 50-100 and tune it by profiling. A lower number costs more
    /// writes; a higher one replays more events on load.
    Every(u64),
    /// Load existing snapshots but never save, e.g. on a read replica.
    Never,
}

impl Policy {
    /// Whether to save, given the number of events since the last snapshot.
    ///
    /// Never true without new events, as the snapshot would be unchanged.
    pub(crate) const fn is_due(self, events_since: u64) -> bool {
        events_since > 0
            && match self {
                Self::Always => true,
                Self::Every(threshold) => events_since >= threshold,
                Self::Never => false,
            }
    }

    /// The policy to use for the last save before stopping, when anything left
    /// unsaved would have to be repeated.
    pub(crate) const fn on_stop(self) -> Self {
        match self {
            Self::Always | Self::Every(_) => Self::Always,
            Self::Never => Self::Never,
        }
    }
}

/// Trait for snapshot persistence.
///
/// Implementations only load and save. The caller decides when to save, using a
/// [`Policy`].
// ANCHOR: snapshot_store_trait
pub trait Store<Id: Sync>: Send + Sync {
    /// Position type for tracking snapshot positions.
    ///
    /// For aggregates, this must match `event::Store::Position`. For
    /// projections, subscriptions and reactors, it must match
    /// `subscription::Store::Checkpoint`.
    type Position: Send + Sync;

    /// Error type for snapshot operations.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Load the most recent snapshot for an aggregate.
    ///
    /// Returns `Ok(None)` if no snapshot exists.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying storage fails.
    fn load<T>(
        &self,
        kind: &str,
        id: &Id,
    ) -> impl std::future::Future<Output = Result<Option<Snapshot<Self::Position, T>>, Self::Error>> + Send
    where
        T: DeserializeOwned;

    /// Save a snapshot, replacing any older one.
    ///
    /// Concurrent writers can save out of order, so an implementation must keep
    /// the stored snapshot if its position is the same or later. That is not an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns an error if serialisation or the underlying storage fails.
    fn save<T>(
        &self,
        kind: &str,
        id: &Id,
        snapshot: Snapshot<Self::Position, T>,
    ) -> impl std::future::Future<Output = Result<(), Self::Error>> + Send
    where
        T: Serialize + Send;
}
// ANCHOR_END: snapshot_store_trait

/// No-op snapshot store.
///
/// This implementation:
/// - Always returns `None` from `load()`
/// - Discards all saved snapshots
///
/// Use this as the default when snapshots are not needed.
///
/// Generic over `Pos` to match the `event::Store` position type.
#[derive(Clone, Debug, Default)]
pub struct Disabled<Pos>(std::marker::PhantomData<Pos>);

impl<Pos> Disabled<Pos> {
    /// Create a new no-op snapshot store.
    #[must_use]
    pub const fn new() -> Self {
        Self(std::marker::PhantomData)
    }
}

impl<Id, Pos> Store<Id> for Disabled<Pos>
where
    Id: Send + Sync,
    Pos: Send + Sync,
{
    type Error = Infallible;
    type Position = Pos;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "the explicit Future form would make the Send bound depend on T; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load<T>(&self, _kind: &str, _id: &Id) -> Result<Option<Snapshot<Pos, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        Ok(None)
    }

    fn save<T>(
        &self,
        _kind: &str,
        _id: &Id,
        _snapshot: Snapshot<Pos, T>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Ok(()))
    }
}

/// Saves snapshots to `SS` when a [`Policy`] says to.
///
/// You don't create this yourself. It's in the type of a repository that has
/// snapshots, as returned by
/// [`Repository::with_snapshots`](crate::repository::Repository::with_snapshots):
///
/// ```ignore
/// let repo: Repository<_, snapshot::Enabled<_>> = Repository::new(store)
///     .with_snapshots(snapshot::inmemory::Store::new(), snapshot::Policy::Every(100));
/// ```
#[derive(Clone)]
pub struct Enabled<SS> {
    pub(crate) store: SS,
    pub(crate) policy: Policy,
}

impl<SS> Enabled<SS> {
    pub(crate) const fn new(store: SS, policy: Policy) -> Self {
        Self { store, policy }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_snapshots_load_returns_none() {
        let store = Disabled::<u64>::new();
        let result: Option<Snapshot<u64, String>> = store.load("test", &"id").await.unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn policy_saves_only_when_due() {
        let due = |policy: Policy| [0, 1, 2, 3, 100].map(|n| policy.is_due(n));
        assert_eq!(due(Policy::Always), [false, true, true, true, true]);
        assert_eq!(due(Policy::Every(3)), [false, false, false, true, true]);
        assert_eq!(due(Policy::Never), [false; 5]);
    }

    #[test]
    fn stopping_saves_anything_unsaved_except_with_never() {
        let due = |policy: Policy| [0, 1, 2].map(|n| policy.on_stop().is_due(n));
        assert_eq!(due(Policy::Always), [false, true, true]);
        assert_eq!(due(Policy::Every(3)), [false, true, true]);
        assert_eq!(due(Policy::Never), [false; 3]);
    }
}
