//! Snapshot support for optimised aggregate loading.
//!
//! Snapshots persist aggregate state at a point in time, reducing the number of
//! events that need to be replayed when loading an aggregate. This module
//! provides:
//!
//! - [`Snapshot`] - Point-in-time aggregate state
//! - [`Key`] - What a snapshot is of
//! - [`Store`] - Trait for snapshot persistence: *how* to save
//! - [`Policy`] - *When* to save
//! - [`Enabled`] and [`Disabled`] - Whether a
//!   [`Repository`](crate::repository::Repository) has snapshots
//! - [`inmemory`] - In-memory reference implementation

use std::{
    collections::BTreeSet,
    convert::Infallible,
    fmt::{self, Display},
};

use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::{aggregate::Aggregate, event, projection::Projection, reactor::Reactor};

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

/// Identifies a saved snapshot.
// ANCHOR: snapshot_key
#[derive(Debug, Eq, PartialEq, Hash)]
pub struct Key<'a, Id> {
    /// The `KIND` of the aggregate, projection or reactor.
    pub kind: &'static str,
    /// Which revision of it saved the snapshot.
    pub revision: Revision,
    /// Which instance of it this is.
    pub id: &'a Id,
}
// ANCHOR_END: snapshot_key

impl<Id> Clone for Key<'_, Id> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Id> Copy for Key<'_, Id> {}

impl<'a, Id> Key<'a, Id> {
    /// The key for an aggregate, given its id in the event store.
    #[must_use]
    pub fn aggregate<A: Aggregate>(id: &'a Id) -> Self {
        Self {
            kind: A::KIND,
            revision: Revision::default(),
            id,
        }
    }

    /// The key for a reactor's checkpoint, given its
    /// [`checkpoint_id`](Reactor::checkpoint_id).
    #[must_use]
    pub fn reactor<R: Reactor>(id: &'a Id) -> Self {
        Self {
            kind: R::KIND,
            revision: Revision::default(),
            id,
        }
    }

    /// The key for an instance of a projection that reads from event store `S`.
    ///
    /// Its revision comes from the projection's
    /// [`filters`](Projection::filters). Different aggregate ids must display
    /// differently, as they do for all ordinary id types.
    #[must_use]
    pub fn projection<P, S>(id: &'a Id) -> Self
    where
        P: Projection<InstanceId = Id>,
        S: event::Store<Id = P::AggregateId, Metadata = P::Metadata>,
        S::Id: Display,
    {
        Self {
            kind: P::KIND,
            revision: Revision::from_filters(&P::filters::<S>(id).routes.event_filters()),
            id,
        }
    }
}

/// Tells apart snapshots that can't stand in for each other, though they are of
/// the same thing.
///
/// A projection's snapshot only holds the events that its filters selected, so
/// it is of no use once they change. Each set of filters is therefore a
/// revision of its own. The order of the filters and any duplicates make no
/// difference.
///
/// Aggregates and reactors only have the default revision.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Revision(Uuid);

impl Revision {
    fn from_filters<Id: Display, Pos>(filters: &[event::Filter<Id, Pos>]) -> Self {
        let selected: BTreeSet<_> = filters
            .iter()
            .map(|filter| {
                let event::Filter {
                    event_kind,
                    aggregate_kind,
                    aggregate_id,
                    after_position: _,
                } = filter;
                let aggregate_id = aggregate_id.as_ref().map(ToString::to_string);
                (event_kind, aggregate_kind, aggregate_id)
            })
            .collect();
        let selected = serde_json::to_vec(&selected).expect("text can always be serialised");
        // This is saved, so it needs a hash that never changes.
        Self(Uuid::new_v5(&Uuid::nil(), &selected))
    }
}

impl From<Uuid> for Revision {
    fn from(revision: Uuid) -> Self {
        Self(revision)
    }
}

impl From<Revision> for Uuid {
    fn from(Revision(revision): Revision) -> Self {
        revision
    }
}

impl Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// When to save a snapshot.
///
/// Passed alongside a [`Store`], so one store can serve several uses at
/// different cadences.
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

    /// Load the most recent snapshot saved under `key`.
    ///
    /// Returns `Ok(None)` if there isn't one. Every part of the key must match.
    /// In particular, a snapshot from another [`Revision`] would give the wrong
    /// state.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying storage fails.
    fn load<T>(
        &self,
        key: Key<'_, Id>,
    ) -> impl std::future::Future<Output = Result<Option<Snapshot<Self::Position, T>>, Self::Error>> + Send
    where
        T: DeserializeOwned;

    /// Save a snapshot under `key`, replacing any older one.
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
        key: Key<'_, Id>,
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
    async fn load<T>(&self, _key: Key<'_, Id>) -> Result<Option<Snapshot<Pos, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        Ok(None)
    }

    fn save<T>(
        &self,
        _key: Key<'_, Id>,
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

    /// Save a snapshot if the policy says it is due, resetting `events_since`
    /// once it is saved.
    pub(crate) async fn save_if_due<Id, T>(
        &self,
        key: Key<'_, Id>,
        events_since: &mut u64,
        snapshot: Snapshot<SS::Position, T>,
    ) -> Result<(), SS::Error>
    where
        Id: Sync,
        T: Serialize + Send,
        SS: Store<Id>,
    {
        if self.policy.is_due(*events_since) {
            self.store.save(key, snapshot).await?;
            *events_since = 0;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_snapshots_load_returns_none() {
        let store = Disabled::<u64>::new();
        let key = Key {
            kind: "test",
            revision: Revision::default(),
            id: &"id",
        };
        let result: Option<Snapshot<u64, String>> = store.load(key).await.unwrap();
        assert!(result.is_none());
    }

    fn revision(filters: &[event::Filter<String>]) -> Revision {
        Revision::from_filters(filters)
    }

    /// If this fails, upgrading the library would discard every projection
    /// snapshot.
    #[test]
    fn revision_is_stable() {
        let filters = [
            event::Filter::for_event("added"),
            event::Filter::for_aggregate("removed", "counter", "c1"),
            event::Filter::for_stream("order", "o1"),
        ];
        assert_eq!(
            revision(&filters).to_string(),
            "2a3a6ff3-7ffc-55f0-841f-05585ce1d2a4"
        );
    }

    #[test]
    fn revision_ignores_order_and_duplicates() {
        let (a, b) = (event::Filter::for_event("a"), event::Filter::for_event("b"));
        assert_eq!(
            revision(&[a.clone(), b.clone()]),
            revision(&[b.clone(), a, b])
        );
    }

    #[test]
    fn revision_depends_on_every_part_of_a_filter() {
        let filters = [
            vec![],
            vec![event::Filter::for_event("a")],
            vec![event::Filter::for_event("b")],
            vec![event::Filter::for_event("a"), event::Filter::for_event("b")],
            vec![event::Filter::for_event("a\nb")],
            vec![event::Filter::for_stream("a", "1")],
            vec![event::Filter::for_aggregate("a", "a", "1")],
            vec![event::Filter::for_aggregate("a", "b", "1")],
            vec![event::Filter::for_aggregate("a", "a", "2")],
        ];
        let mut revisions: BTreeSet<_> = filters.iter().map(|filters| revision(filters)).collect();
        revisions.insert(Revision::default());
        assert_eq!(revisions.len(), filters.len() + 1);
    }

    #[test]
    fn policy_saves_only_when_due() {
        let due = |policy: Policy| [0, 1, 2, 3, 100].map(|n| policy.is_due(n));
        assert_eq!(due(Policy::Always), [false, true, true, true, true]);
        assert_eq!(due(Policy::Every(3)), [false, false, false, true, true]);
        assert_eq!(due(Policy::Never), [false; 5]);
    }
}
