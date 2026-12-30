//! In-memory event store implementation for testing.
//!
//! This module provides [`Store`], a thread-safe in-memory implementation of
//! [`event::Store`] suitable for unit tests and examples.
//!
//! # Example
//!
//! ```
//! use sourcery_core::event::inmemory;
//!
//! let store: inmemory::Store<String, ()> = inmemory::Store::new();
//! ```

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use futures_core::Stream;
use nonempty::NonEmpty;
use tokio::sync::broadcast;

use crate::{
    event::{self, Uuid},
    subscription::{self, Checkpointed, Delivery},
};

/// An event as this store keeps it.
type StoredEvent<Id, M> = event::Envelope<Id, u64, serde_json::Value, M>;

/// Capacity of the commit-notification broadcast channel. A subscriber that
/// lags this far behind misses notifications but recovers on the next one,
/// since each notification triggers a full re-drain past its cursor.
const NOTIFY_CHANNEL_CAPACITY: usize = 1024;

/// In-memory event store that keeps all events in one list.
///
/// Uses a global sequence counter (`Position = u64`) to maintain chronological
/// ordering across streams, enabling cross-aggregate projections that need to
/// interleave events by time rather than by stream name.
///
/// Generic over:
/// - `Id`: Aggregate identifier type (must be hashable/equatable for map keys)
/// - `M`: Metadata type (use `()` when not needed)
///
/// This store uses `serde_json::Value` as the internal data representation.
#[derive(Clone)]
pub struct Store<Id, M> {
    inner: Arc<RwLock<Inner<Id, M>>>,
}

/// Shared mutable state of the in-memory store, protected by an `RwLock`.
struct Inner<Id, M> {
    /// The events of every stream, ordered by position.
    events: Vec<StoredEvent<Id, M>>,
    /// The position of the last event in each stream.
    versions: HashMap<StreamKey<Id>, u64>,
    /// Broadcasts the position of newly committed events. Subscribers use this
    /// to detect live writes without polling.
    notify_tx: broadcast::Sender<u64>,
}

impl<Id, M> Inner<Id, M> {
    /// The position of the last event in the store.
    fn latest(&self) -> Option<u64> {
        self.events.last().map(|event| event.position)
    }

    /// The events after `position`, or all of them if it is `None`. This finds
    /// the first one without looking at everything before it.
    fn events_after(&self, position: Option<u64>) -> &[StoredEvent<Id, M>] {
        let start = self
            .events
            .partition_point(|event| Some(event.position) <= position);
        &self.events[start..]
    }
}

impl<Id, M> Store<Id, M> {
    /// Create an empty in-memory store.
    ///
    /// Event positions start at `0` and increase globally across all streams.
    #[must_use]
    pub fn new() -> Self {
        let (notify_tx, _) = broadcast::channel(NOTIFY_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(RwLock::new(Inner {
                events: Vec::new(),
                versions: HashMap::new(),
                notify_tx,
            })),
        }
    }
}

impl<Id, M> Default for Store<Id, M> {
    fn default() -> Self {
        Self::new()
    }
}

/// Error type for in-memory store.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("serialization error: {0}")]
    Serialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
    #[error("deserialization error: {0}")]
    Deserialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

impl<Id, M> event::Store for Store<Id, M>
where
    Id: Clone + Eq + std::hash::Hash + Send + Sync + 'static,
    M: Clone + Send + Sync + 'static,
{
    // Positions are assigned and become visible in the same order, so they also
    // work as the cursor.
    type Checkpoint = u64;
    type Data = serde_json::Value;
    type Error = Error;
    type Id = Id;
    type Metadata = M;
    type Position = u64;

    fn decode_event<E>(
        &self,
        stored: &event::Envelope<Self::Id, Self::Position, Self::Data, Self::Metadata>,
    ) -> Result<E, Self::Error>
    where
        E: crate::event::DomainEvent + serde::de::DeserializeOwned,
    {
        serde::Deserialize::deserialize(&stored.data)
            .map_err(|e| Error::Deserialization(Box::new(e)))
    }

    #[tracing::instrument(skip(self, aggregate_id))]
    fn stream_version<'a>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
    ) -> impl Future<Output = Result<Option<u64>, Self::Error>> + Send + 'a {
        let stream_key = StreamKey::new(aggregate_kind, aggregate_id.clone());
        let version = {
            let inner = self.inner.read().expect("in-memory store lock poisoned");
            inner.versions.get(&stream_key).copied()
        };
        tracing::trace!(?version, "retrieved stream version");
        std::future::ready(Ok(version))
    }

    #[tracing::instrument(skip(self, aggregate_id, events, metadata), fields(event_count = events.len()))]
    fn commit_events<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> impl Future<Output = Result<event::Committed<u64, u64>, event::CommitError<Self::Error>>>
    + Send
    + 'a
    where
        E: crate::event::Kind + serde::Serialize + Send + Sync + 'a,
        Self::Metadata: Clone,
    {
        let result = (|| {
            let staged = stage_events(&events)
                .map_err(|(index, source)| event::CommitError::Serialization { index, source })?;

            let mut inner = self.inner.write().expect("in-memory store lock poisoned");
            let (last_position, notify_tx) =
                commit_staged(&mut inner, aggregate_kind, aggregate_id, staged, metadata);
            drop(inner);
            // Notify subscribers of the new position (ignore send errors -- no
            // receivers is fine)
            let _ = notify_tx.send(last_position);
            tracing::debug!(events_appended = events.len(), "events committed to stream");
            Ok(event::Committed {
                last_position,
                checkpoint: last_position,
            })
        })();

        std::future::ready(result)
    }

    #[tracing::instrument(skip(self, aggregate_id, events, metadata), fields(event_count = events.len()))]
    fn commit_events_optimistic<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        expected_version: Option<Self::Position>,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> impl Future<
        Output = Result<event::Committed<u64, u64>, event::OptimisticCommitError<u64, Self::Error>>,
    > + Send
    + 'a
    where
        E: crate::event::Kind + serde::Serialize + Send + Sync + 'a,
        Self::Metadata: Clone,
    {
        let result = (|| {
            let staged = stage_events(&events).map_err(|(index, source)| {
                event::OptimisticCommitError::Serialization { index, source }
            })?;

            let mut inner = self.inner.write().expect("in-memory store lock poisoned");
            let stream_key = StreamKey::new(aggregate_kind, aggregate_id.clone());

            let current = inner.versions.get(&stream_key).copied();

            if current != expected_version {
                tracing::debug!(?expected_version, ?current, "version mismatch");
                return Err(event::ConcurrencyConflict {
                    expected: expected_version,
                    actual: current,
                }
                .into());
            }

            let (last_position, notify_tx) =
                commit_staged(&mut inner, aggregate_kind, aggregate_id, staged, metadata);
            drop(inner);
            let _ = notify_tx.send(last_position);
            tracing::debug!(
                events_appended = events.len(),
                "events committed to stream (optimistic)"
            );
            Ok(event::Committed {
                last_position,
                checkpoint: last_position,
            })
        })();

        std::future::ready(result)
    }

    #[tracing::instrument(skip(self, filters), fields(filter_count = filters.len()))]
    fn load_events(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
    ) -> impl Stream<Item = Result<event::Of<Self>, Self::Error>> + Send {
        // Copied up front, so that the lock isn't held while the caller works
        // through the events. The whole history is in memory anyway.
        let events: Vec<_> = {
            let inner = self.inner.read().expect("in-memory store lock poisoned");
            matching(&inner.events, filters).cloned().collect()
        };

        tracing::debug!(events_loaded = events.len(), "loaded events from store");
        tokio_stream::iter(events.into_iter().map(Ok))
    }
}

impl<Id, M> subscription::Store for Store<Id, M>
where
    Id: Clone + Eq + std::hash::Hash + Send + Sync + 'static,
    M: Clone + Send + Sync + 'static,
{
    // The in-memory store assigns positions under a write lock from a single
    // global counter, so positions are already gap-free in commit order. The
    // checkpoint is therefore just the position.
    fn subscribe(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        from: Option<Self::Checkpoint>,
    ) -> impl Stream<Item = Result<Delivery<Self>, Self::Error>> + Send + '_ {
        let filters = filters.to_vec();
        let inner = self.inner.clone();

        // Subscribe to broadcast FIRST to avoid missing events committed
        // between the historical load and live listening.
        let mut rx = {
            let guard = inner.read().expect("in-memory store lock poisoned");
            guard.notify_tx.subscribe()
        };

        async_stream::stream! {
            let mut last_position = from;

            // The first pass catches up, and each later one is woken by a
            // commit. They work the same way.
            loop {
                // Read under one lock, so the frontier covers every matching
                // event in the batch.
                let (events, frontier) = {
                    let guard = inner.read().expect("in-memory store lock poisoned");
                    let events: Vec<_> = matching(guard.events_after(last_position), &filters)
                        .cloned()
                        .collect();
                    (events, guard.latest())
                };
                // The next pass starts after everything this one looked at,
                // whether it matched or not.
                last_position = last_position.max(frontier);

                for event in events {
                    let checkpoint = event.position;
                    yield Ok(Delivery::Event(Checkpointed { checkpoint, event }));
                }
                if let Some(frontier) = frontier {
                    yield Ok(Delivery::Frontier(frontier));
                }

                // Wait for the next commit, then loop to re-drain. A lagged
                // receiver still triggers a drain; a closed channel ends the
                // stream.
                if rx.recv().await == Err(broadcast::error::RecvError::Closed) {
                    break;
                }
            }
        }
    }

    // Positions are assigned under the write lock, so everything visible is
    // final.
    fn frontier(
        &self,
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send {
        self.latest_checkpoint()
    }

    fn load_range(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        after: Option<&Self::Checkpoint>,
        up_to: Option<&Self::Checkpoint>,
    ) -> impl Stream<Item = Result<event::Of<Self>, Self::Error>> + Send {
        let events: Vec<_> = {
            let inner = self.inner.read().expect("in-memory store lock poisoned");
            let in_range =
                |event: &&StoredEvent<Id, M>| up_to.is_none_or(|up_to| event.position <= *up_to);
            matching(inner.events_after(after.copied()), filters)
                .take_while(in_range)
                .cloned()
                .collect()
        };
        tokio_stream::iter(events.into_iter().map(Ok))
    }

    fn latest_matching_checkpoint(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send {
        let latest = {
            let guard = self.inner.read().expect("in-memory store lock poisoned");
            matching(&guard.events, filters)
                .next_back()
                .map(|event| event.position)
        };
        std::future::ready(Ok(latest))
    }

    fn latest_checkpoint(
        &self,
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send {
        let latest = self
            .inner
            .read()
            .expect("in-memory store lock poisoned")
            .latest();
        std::future::ready(Ok(latest))
    }
}

/// Serialise events to `(kind, json)` pairs, reporting the offending index on
/// failure so callers can build their commit-specific `Serialization` variant.
fn stage_events<E>(events: &NonEmpty<E>) -> Result<Vec<(String, serde_json::Value)>, (usize, Error)>
where
    E: crate::event::Kind + serde::Serialize,
{
    let mut staged = Vec::with_capacity(events.len());
    for (index, event) in events.iter().enumerate() {
        let data =
            serde_json::to_value(event).map_err(|e| (index, Error::Serialization(Box::new(e))))?;
        staged.push((event.kind().to_string(), data));
    }
    Ok(staged)
}

/// Append a batch of pre-serialised events to the store, assigning positions.
///
/// The caller must hold the write lock and pass `&mut *inner`. The function
/// clones `notify_tx` before returning so the caller can drop the lock and
/// then send the notification outside of the critical section.
fn commit_staged<Id, M>(
    inner: &mut Inner<Id, M>,
    aggregate_kind: &str,
    aggregate_id: &Id,
    staged: Vec<(String, serde_json::Value)>,
    metadata: &M,
) -> (u64, broadcast::Sender<u64>)
where
    Id: Clone + Eq + std::hash::Hash,
    M: Clone,
{
    let first_position = inner.latest().map_or(0, |latest| latest + 1);
    let mut last_position = first_position;

    for (position, (kind, data)) in (first_position..).zip(staged) {
        last_position = position;
        inner.events.push(event::Envelope {
            id: Uuid::new_v4(),
            aggregate_kind: aggregate_kind.to_string(),
            aggregate_id: aggregate_id.clone(),
            kind,
            position,
            data,
            metadata: metadata.clone(),
        });
    }

    let stream_key = StreamKey::new(aggregate_kind, aggregate_id.clone());
    inner.versions.insert(stream_key, last_position);
    let notify_tx = inner.notify_tx.clone();
    (last_position, notify_tx)
}

/// The events that satisfy *any* of the filters, each of them once. This is the
/// same as the `UNION` in the Postgres store.
fn matching<'a, Id, M>(
    events: &'a [StoredEvent<Id, M>],
    filters: &'a [event::Filter<Id, u64>],
) -> impl DoubleEndedIterator<Item = &'a StoredEvent<Id, M>>
where
    Id: Eq,
{
    events
        .iter()
        .filter(|event| filters.iter().any(|filter| filter_matches(filter, event)))
}

/// Whether `event` satisfies `filter`: any present event kind and
/// aggregate scope must match, and the position must be past `after_position`.
///
/// Mirrors the per-filter `WHERE` clause built by the Postgres store, so both
/// stores agree on which events a filter set selects.
fn filter_matches<Id, M>(filter: &event::Filter<Id, u64>, event: &StoredEvent<Id, M>) -> bool
where
    Id: Eq,
{
    filter.selects(event)
        && filter
            .after_position
            .is_none_or(|after| event.position > after)
}

/// Internal identifier for a single aggregate stream.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StreamKey<Id> {
    aggregate_kind: String,
    aggregate_id: Id,
}

impl<Id> StreamKey<Id> {
    /// Construct a stable key for a single aggregate stream.
    pub(crate) fn new(aggregate_kind: impl Into<String>, aggregate_id: Id) -> Self {
        Self {
            aggregate_kind: aggregate_kind.into(),
            aggregate_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde::{Deserialize, Serialize};
    use tokio_stream::StreamExt as _;

    use super::*;
    use crate::{
        event::{DomainEvent, Store as _},
        subscription::Store as _,
    };

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct TestEvent {
        value: i32,
    }

    impl DomainEvent for TestEvent {
        const KIND: &'static str = "test-event";
    }

    #[test]
    fn new_is_empty() {
        let store = Store::<String, ()>::new();
        let inner = store.inner.read().unwrap();
        assert!(inner.events.is_empty());
        assert!(inner.versions.is_empty());
        drop(inner);
    }

    #[test]
    fn decode_event_deserializes() {
        let store = Store::<String, ()>::new();
        let event = TestEvent { value: 42 };
        let data = serde_json::to_value(&event).unwrap();

        // Create a stored event
        let stored = event::Envelope {
            id: Uuid::nil(),
            aggregate_kind: "test-agg".to_string(),
            aggregate_id: "id".to_string(),
            kind: "test-event".to_string(),
            position: 0,
            data,
            metadata: (),
        };

        let decoded: TestEvent = store.decode_event(&stored).unwrap();
        assert_eq!(decoded, event);
    }

    #[test]
    fn error_display_serialization() {
        let err = Error::Serialization(Box::new(std::io::Error::other("test")));
        assert!(err.to_string().contains("serialization error"));
    }

    #[test]
    fn error_display_deserialization() {
        let err = Error::Deserialization(Box::new(std::io::Error::other("test")));
        assert!(err.to_string().contains("deserialization error"));
    }

    #[tokio::test]
    async fn version_returns_none_for_new_stream() {
        let store = Store::<String, ()>::new();
        let version = store
            .stream_version("test-agg", &"id".to_string())
            .await
            .unwrap();
        assert!(version.is_none());
    }

    #[tokio::test]
    async fn version_returns_position_after_commit() {
        let store = Store::<String, ()>::new();
        let id = "id".to_string();
        let events = NonEmpty::singleton(TestEvent { value: 1 });

        store
            .commit_events("test-agg", &id, events, &())
            .await
            .unwrap();

        let version = store.stream_version("test-agg", &id).await.unwrap();
        assert_eq!(version, Some(0));
    }

    #[tokio::test]
    async fn commit_with_wrong_version_returns_conflict() {
        let store = Store::<String, ()>::new();
        let id = "id".to_string();
        let events1 = NonEmpty::singleton(TestEvent { value: 1 });

        // First, create the stream
        store
            .commit_events("test-agg", &id, events1, &())
            .await
            .unwrap();

        // Try to commit with wrong expected version
        let events2 = NonEmpty::singleton(TestEvent { value: 2 });
        let result = store
            .commit_events_optimistic("test-agg", &id, Some(99), events2, &())
            .await;

        assert!(matches!(
            result,
            Err(event::OptimisticCommitError::Conflict(_))
        ));
    }

    #[tokio::test]
    async fn commit_new_stream_fails_if_stream_exists() {
        let store = Store::<String, ()>::new();
        let id = "id".to_string();
        let events = NonEmpty::singleton(TestEvent { value: 1 });

        // First, create the stream
        let first = store
            .commit_events("test-agg", &id, events, &())
            .await
            .unwrap();

        // Try to commit expecting new stream
        let events2 = NonEmpty::singleton(TestEvent { value: 2 });
        let result = store
            .commit_events_optimistic("test-agg", &id, None, events2, &())
            .await;

        let Err(event::OptimisticCommitError::Conflict(conflict)) = result else {
            panic!("expected a conflict, got {result:?}");
        };
        assert_eq!(conflict.expected, None);
        assert_eq!(conflict.actual, Some(first.last_position));
    }

    #[tokio::test]
    async fn load_merges_streams_and_ignores_later_commits() {
        let store = Store::<String, ()>::new();
        for value in 0..1_000 {
            store
                .commit_events(
                    "test-agg",
                    &(value % 10).to_string(),
                    NonEmpty::singleton(TestEvent { value }),
                    &(),
                )
                .await
                .unwrap();
        }

        let filters = [event::Filter::for_event(TestEvent::KIND)];
        let mut events = std::pin::pin!(store.load_events(&filters));
        let mut values = Vec::new();
        while let Some(event) = events.next().await {
            let event: TestEvent = store.decode_event(&event.unwrap()).unwrap();
            values.push(event.value);
            if values.len() == 1 {
                // This would hang if the stream held the store's lock.
                store
                    .commit_events(
                        "test-agg",
                        &"0".to_string(),
                        NonEmpty::singleton(event),
                        &(),
                    )
                    .await
                    .unwrap();
            }
        }

        assert_eq!(values, (0..1_000).collect::<Vec<_>>());
    }

    /// Metadata that counts how often it is cloned, and so how often events
    /// are.
    #[derive(Debug, Default)]
    struct CountClones(Arc<AtomicUsize>);

    impl Clone for CountClones {
        fn clone(&self) -> Self {
            self.0.fetch_add(1, Ordering::Relaxed);
            Self(Arc::clone(&self.0))
        }
    }

    #[tokio::test]
    async fn a_live_event_does_not_copy_the_history() {
        let store = Store::<String, CountClones>::new();
        let metadata = CountClones::default();
        let id = "id".to_string();
        let commit = |value| {
            let events = NonEmpty::singleton(TestEvent { value });
            store.commit_events("test-agg", &id, events, &metadata)
        };
        for value in 0..100 {
            commit(value).await.unwrap();
        }

        let filters = [event::Filter::for_event(TestEvent::KIND)];
        let mut deliveries = std::pin::pin!(store.subscribe(&filters, None));
        for _ in 0..100 {
            let delivery = deliveries.next().await.unwrap().unwrap();
            assert!(matches!(delivery, Delivery::Event(_)));
        }
        let delivery = deliveries.next().await.unwrap().unwrap();
        assert!(matches!(delivery, Delivery::Frontier(99)));

        let before = metadata.0.load(Ordering::Relaxed);
        commit(100).await.unwrap();
        let Delivery::Event(live) = deliveries.next().await.unwrap().unwrap() else {
            panic!("expected the live event");
        };
        assert_eq!(live.checkpoint, 100);
        // Once to store the event, and once to deliver it.
        assert_eq!(metadata.0.load(Ordering::Relaxed) - before, 2);
    }

    #[tokio::test]
    async fn subscribing_from_a_later_checkpoint_waits_for_it_to_pass() {
        let store = Store::<String, ()>::new();
        let id = "id".to_string();
        let commit = |value| {
            let events = NonEmpty::singleton(TestEvent { value });
            store.commit_events("test-agg", &id, events, &())
        };
        commit(0).await.unwrap();

        let filters = [event::Filter::for_event(TestEvent::KIND)];
        let mut deliveries = std::pin::pin!(store.subscribe(&filters, Some(1)));
        let delivery = deliveries.next().await.unwrap().unwrap();
        assert!(matches!(delivery, Delivery::Frontier(0)));

        commit(1).await.unwrap();
        commit(2).await.unwrap();
        let Delivery::Event(live) = deliveries.next().await.unwrap().unwrap() else {
            panic!("expected the live event");
        };
        assert_eq!(live.checkpoint, 2);
    }
}
