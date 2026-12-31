//! Domain events, and the trait for storing them.
//!
//! [`DomainEvent`] is the lightweight trait every concrete event struct
//! implements. It intentionally avoids persistence concerns; serialisation is
//! handled by the event [`Store`].

use std::future::Future;

use futures_core::Stream;
pub use nonempty::NonEmpty;
use serde::{Serialize, de::DeserializeOwned};
pub use uuid::Uuid;

mod concurrency;
pub mod inmemory;

pub use concurrency::ConcurrencyConflict;

/// An event as stored by `S`.
pub(crate) type Of<S> =
    Envelope<<S as Store>::Id, <S as Store>::Position, <S as Store>::Data, <S as Store>::Metadata>;

/// Error returned when deserialising a stored event fails.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError<StoreError> {
    /// The event isn't one that is allowed here, such as a second creation
    /// event.
    #[error("unexpected event kind `{kind}`, expected one of {expected:?}")]
    UnexpectedKind {
        /// The kind of the event.
        kind: String,
        /// The kinds that are allowed.
        expected: &'static [&'static str],
    },
    /// The store failed to deserialise the event data.
    #[error("store error: {0}")]
    Store(#[source] StoreError),
}

/// Marker trait for events that can be persisted by the event store.
///
/// Each event carries a unique [`Self::KIND`] identifier so the repository can
/// route stored bytes back to the correct type when rebuilding aggregates or
/// projections.
///
/// Derive it with `#[derive(DomainEvent)]` and `#[event(kind = "...")]`.
pub trait DomainEvent {
    const KIND: &'static str;
}

/// Extension trait for getting the event kind from an event instance.
///
/// This trait has a blanket implementation for all types that implement
/// [`DomainEvent`], ensuring that the `kind()` method always returns the
/// same value as the `KIND` constant.
///
/// # Relationship to `DomainEvent`
///
/// You should implement [`DomainEvent`] on your event types. This trait
/// (`Kind`) is automatically derived from `DomainEvent` and provides
/// an instance method `kind()` that returns the same value as the `KIND`
/// constant.
///
/// **You never need to implement this trait yourself** - it's automatically
/// available on any type that implements `DomainEvent`.
pub trait Kind {
    /// Return the event kind string for this instance.
    fn kind(&self) -> &'static str;
}

impl<T: DomainEvent> Kind for T {
    fn kind(&self) -> &'static str {
        T::KIND
    }
}

/// Trait for event sum types that can deserialise themselves from stored
/// events.
///
/// Implemented by event enums to deserialise stored events.
///
/// Deriving [`Aggregate`](crate::aggregate::Aggregate) includes a
/// `Decode` implementation for the generated sum type. Custom enums
/// can opt in manually using the pattern illustrated below.
pub trait Decode: Sized {
    /// The list of event kinds this sum type can deserialise.
    ///
    /// This data is generated automatically when using the derive macros.
    const KINDS: &'static [&'static str];

    /// Deserialise an event from stored representation.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::UnexpectedKind`] if the event kind is not
    /// recognised, or [`DecodeError::Store`] if deserialisation fails.
    fn from_stored<S: Store>(
        stored: &Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &S,
    ) -> Result<Self, DecodeError<S::Error>>;
}

/// For an aggregate that no event can update.
impl Decode for ! {
    const KINDS: &'static [&'static str] = &[];

    fn from_stored<S: Store>(
        stored: &Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        _store: &S,
    ) -> Result<Self, DecodeError<S::Error>> {
        Err(DecodeError::UnexpectedKind {
            kind: stored.kind.clone(),
            expected: Self::KINDS,
        })
    }
}

/// Abstraction over the persistence layer for event streams.
///
/// This trait supports both stream-based and type-partitioned storage
/// implementations. Stores own event serialisation/deserialisation.
///
/// Associated types allow stores to customise their behaviour:
/// - `Id`: Aggregate identifier type
/// - `Position`: Where an event sits in its stream, which is also the stream's
///   version (e.g., `u64`)
/// - `Metadata`: Infrastructure metadata type (timestamps, causation tracking,
///   etc.)
/// - `Data`: Serialised event payload type (e.g., `serde_json::Value` for JSON)
// ANCHOR: event_store_trait
pub trait Store: Send + Sync {
    /// Aggregate identifier type.
    ///
    /// This type must be clonable so repositories can reuse IDs across calls.
    /// Common choices: `String`, `Uuid`, or custom ID types.
    type Id: Clone + PartialEq + Send + Sync + 'static;

    /// Position type used for ordering events and version checking.
    ///
    /// Every event in a stream must have a different position. Writes compare
    /// positions to detect that the stream has changed since it was read, so a
    /// type like `()`, whose values are all equal, would miss conflicts.
    type Position: Clone + PartialEq + std::fmt::Debug + Send + Sync + 'static;

    /// Opaque, ordered cursor for [subscriptions], which is not the same as
    /// [`Position`](Self::Position). Use `()` if the store doesn't support
    /// them.
    ///
    /// Checkpoints must increase in the order events are delivered, so that a
    /// subscriber can deduplicate and resume using a single value.
    ///
    /// [subscriptions]: crate::subscription::Store
    type Checkpoint: Clone + Ord + Serialize + DeserializeOwned + Send + Sync + 'static;

    /// Store-specific error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Metadata type for infrastructure concerns.
    type Metadata: Send + Sync + 'static;

    /// Serialised event payload type.
    ///
    /// This is the format used to store event data internally. Common choices:
    /// - `serde_json::Value` for JSON-based stores
    /// - `Vec<u8>` for binary stores
    type Data: Clone + Send + Sync + 'static;

    /// Decode a stored event into a concrete event type.
    ///
    /// Deserialises the `data` field of a [`Envelope`] back into a domain
    /// event.
    ///
    /// # Errors
    ///
    /// Returns an error if deserialisation fails.
    fn decode_event<E>(
        &self,
        stored: &Envelope<Self::Id, Self::Position, Self::Data, Self::Metadata>,
    ) -> Result<E, Self::Error>
    where
        E: DomainEvent + DeserializeOwned;

    /// Get the current version (latest position) for an aggregate stream.
    ///
    /// Returns `None` for streams with no events.
    ///
    /// # Errors
    ///
    /// Returns a store-specific error when the operation fails.
    fn stream_version<'a>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
    ) -> impl Future<Output = Result<Option<Self::Position>, Self::Error>> + Send + 'a;

    /// Commit events to an aggregate stream without version checking.
    ///
    /// Events are serialised and persisted atomically. No conflict detection
    /// is performed (last-writer-wins).
    ///
    /// # Errors
    ///
    /// Returns [`CommitError::Serialization`] if an event fails to serialise,
    /// or [`CommitError::Store`] if persistence fails.
    #[allow(clippy::type_complexity)]
    fn commit_events<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> impl Future<
        Output = Result<Committed<Self::Position, Self::Checkpoint>, CommitError<Self::Error>>,
    > + Send
    + 'a
    where
        E: Kind + Serialize + Send + Sync + 'a,
        Self::Metadata: Clone;

    /// Commit events to an aggregate stream with optimistic concurrency
    /// control.
    ///
    /// Events are serialised and persisted atomically. The commit fails if:
    /// - `expected_version` is `Some(v)` and the current version differs from
    ///   `v`
    /// - `expected_version` is `None` and the stream already has events (new
    ///   aggregate expected)
    ///
    /// # Errors
    ///
    /// Returns [`OptimisticCommitError::Serialization`] if an event fails to
    /// serialise, [`OptimisticCommitError::Conflict`] if the version check
    /// fails, or [`OptimisticCommitError::Store`] if persistence fails.
    #[allow(clippy::type_complexity)]
    fn commit_events_optimistic<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        expected_version: Option<Self::Position>,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> impl Future<
        Output = Result<
            Committed<Self::Position, Self::Checkpoint>,
            OptimisticCommitError<Self::Position, Self::Error>,
        >,
    > + Send
    + 'a
    where
        E: Kind + Serialize + Send + Sync + 'a,
        Self::Metadata: Clone;

    /// Load events matching the specified filters.
    ///
    /// Each filter describes an event kind, an aggregate identity, or both:
    /// - [`Filter::for_event`] loads every event of the given kind
    /// - [`Filter::for_aggregate`] loads those of a single aggregate instance
    /// - [`Filter::for_stream`] loads every event of an aggregate instance,
    ///   whatever its kind
    ///
    /// The stream yields each matching event once, ordered by position, and
    /// then ends. The events are applied as they arrive, so a store that reads
    /// them a few at a time never holds the whole history in memory.
    ///
    /// All the events must come from one consistent view of the store, as if
    /// they were read at a single moment. Take care when reading in pages: if a
    /// position can become visible after a later one, as with a `BIGSERIAL`
    /// column, an event can appear behind the last page and be missed.
    ///
    /// # Errors
    ///
    /// Yields a store-specific error when loading fails. The caller stops at
    /// the first error and discards what it has built so far.
    #[allow(clippy::type_complexity)]
    fn load_events(
        &self,
        filters: &[Filter<Self::Id, Self::Position>],
    ) -> impl Stream<
        Item = Result<Envelope<Self::Id, Self::Position, Self::Data, Self::Metadata>, Self::Error>,
    > + Send;
}
// ANCHOR_END: event_store_trait

/// An event loaded from the store.
///
/// Contains the serialised event data plus store-assigned metadata. Yielded by
/// [`Store::load_events`]. Use [`Store::decode_event`] to
/// deserialise the `data` field back into a domain event.
///
/// # Type Parameters
///
/// - `Id`: The aggregate identifier type
/// - `Pos`: The position type used for ordering
/// - `Data`: The serialised event payload type (e.g., `serde_json::Value`)
/// - `M`: The metadata type
#[derive(Clone, Debug)]
pub struct Envelope<Id, Pos, Data, M> {
    /// Unique to this event. The store assigns it on commit, and it must be the
    /// same every time the event is loaded.
    ///
    /// Don't build it from the position. A database restored from a backup can
    /// give an old position to a new event.
    pub id: Uuid,
    /// The aggregate type identifier (e.g., `"account"`).
    pub aggregate_kind: String,
    /// The aggregate instance identifier.
    pub aggregate_id: Id,
    /// The event type identifier (e.g., `"account.deposited"`).
    pub kind: String,
    /// The global position assigned by the store.
    pub position: Pos,
    /// The serialised event payload.
    pub data: Data,
    /// Infrastructure metadata (timestamps, causation IDs, etc.).
    pub metadata: M,
}

/// Filter describing which events should be loaded from the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter<Id, Pos = ()> {
    /// Only load events of this kind, or of any kind if `None`.
    pub event_kind: Option<String>,
    pub aggregate_kind: Option<String>,
    pub aggregate_id: Option<Id>,
    /// Only load events with position strictly greater than this value.
    /// Used for snapshot-based loading to skip already-applied events.
    pub after_position: Option<Pos>,
}

impl<Id, Pos> Filter<Id, Pos> {
    /// Load all events of the specified kind across every aggregate.
    #[must_use]
    pub fn for_event(kind: impl Into<String>) -> Self {
        Self {
            event_kind: Some(kind.into()),
            aggregate_kind: None,
            aggregate_id: None,
            after_position: None,
        }
    }

    /// Load events of the specified kind for a single aggregate instance.
    #[must_use]
    pub fn for_aggregate(
        event_kind: impl Into<String>,
        aggregate_kind: impl Into<String>,
        aggregate_id: impl Into<Id>,
    ) -> Self {
        Self {
            event_kind: Some(event_kind.into()),
            aggregate_kind: Some(aggregate_kind.into()),
            aggregate_id: Some(aggregate_id.into()),
            after_position: None,
        }
    }

    /// Load every event of a single aggregate instance, whatever its kind.
    ///
    /// The last one's position is the version of the stream. That isn't so when
    /// filtering by kind, as the stream might end with an event of another
    /// kind.
    #[must_use]
    pub fn for_stream(aggregate_kind: impl Into<String>, aggregate_id: impl Into<Id>) -> Self {
        Self {
            event_kind: None,
            aggregate_kind: Some(aggregate_kind.into()),
            aggregate_id: Some(aggregate_id.into()),
            after_position: None,
        }
    }

    /// Only load events with position strictly greater than the given value.
    ///
    /// This is used for snapshot-based loading: load a snapshot at position N,
    /// then load events with `after(N)` to get only the events that occurred
    /// after the snapshot was taken.
    #[must_use]
    pub fn after(mut self, position: Pos) -> Self {
        self.after_position = Some(position);
        self
    }

    /// Whether `event` has the kind and aggregate this filter selects,
    /// disregarding `after_position`.
    pub(crate) fn selects<EventPos, Data, M>(&self, event: &Envelope<Id, EventPos, Data, M>) -> bool
    where
        Id: PartialEq,
    {
        self.event_kind
            .as_ref()
            .is_none_or(|kind| *kind == event.kind)
            && self
                .aggregate_kind
                .as_ref()
                .is_none_or(|kind| *kind == event.aggregate_kind)
            && self
                .aggregate_id
                .as_ref()
                .is_none_or(|id| *id == event.aggregate_id)
    }
}

/// Error from commit operations without version checking.
#[derive(Debug, thiserror::Error)]
pub enum CommitError<StoreError>
where
    StoreError: std::error::Error,
{
    /// Failed to serialise an event.
    #[error("failed to serialize event at index {index}")]
    Serialization {
        index: usize,
        #[source]
        source: StoreError,
    },
    /// Underlying store error.
    #[error("store error: {0}")]
    Store(#[source] StoreError),
}

/// Error from commit operations with optimistic concurrency checking.
#[derive(Debug, thiserror::Error)]
pub enum OptimisticCommitError<Pos, StoreError>
where
    Pos: std::fmt::Debug,
    StoreError: std::error::Error,
{
    /// Failed to serialise an event.
    #[error("failed to serialize event at index {index}")]
    Serialization {
        index: usize,
        #[source]
        source: StoreError,
    },
    /// Concurrency conflict - another writer modified the stream.
    #[error(transparent)]
    Conflict(#[from] ConcurrencyConflict<Pos>),
    /// Underlying store error.
    #[error("store error: {0}")]
    Store(#[source] StoreError),
}

/// Successful commit of events to a stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Committed<Pos, Checkpoint> {
    /// Position of the last event written in the batch.
    pub last_position: Pos,
    /// Checkpoint of the last event written in the batch. A subscription that
    /// has reached it has seen the whole batch.
    pub checkpoint: Checkpoint,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_filter_for_event_is_unrestricted() {
        let filter: Filter<String> = Filter::for_event("my-event");
        assert_eq!(filter.event_kind.as_deref(), Some("my-event"));
        assert_eq!(filter.aggregate_kind, None);
        assert_eq!(filter.aggregate_id, None);
        assert_eq!(filter.after_position, None);
    }

    #[test]
    fn event_filter_for_aggregate_is_restricted() {
        let filter: Filter<String> = Filter::for_aggregate("my-event", "my-aggregate", "123");
        assert_eq!(filter.event_kind.as_deref(), Some("my-event"));
        assert_eq!(filter.aggregate_kind.as_deref(), Some("my-aggregate"));
        assert_eq!(filter.aggregate_id.as_deref(), Some("123"));
        assert_eq!(filter.after_position, None);
    }

    #[test]
    fn event_filter_for_stream_accepts_any_kind() {
        let filter: Filter<String> = Filter::for_stream("my-aggregate", "123");
        assert_eq!(filter.event_kind, None);
        assert_eq!(filter.aggregate_kind.as_deref(), Some("my-aggregate"));
        assert_eq!(filter.aggregate_id.as_deref(), Some("123"));
        assert_eq!(filter.after_position, None);
    }

    #[test]
    fn event_filter_after_sets_after_position() {
        let filter: Filter<String, u64> = Filter::for_event("e").after(10);
        assert_eq!(filter.after_position, Some(10));
    }
}
