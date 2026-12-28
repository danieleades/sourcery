//! Read-side primitives.
//!
//! Projections rebuild query models from streams of stored events. This module
//! provides the projection trait, event application hooks via
//! [`ApplyProjection`], and the [`Filters`] builder that wires everything
//! together.
use std::any::TypeId;

use thiserror::Error;

use crate::{
    aggregate::Aggregate,
    event::{DomainEvent, EventDecodeError, ProjectionEvent},
    key::StorageKey,
    store::{EventFilter, EventStore, StoredEvent},
};

/// A read model built by applying a filtered stream of events.
///
/// The `filters()` method returns both the event filters AND the handlers
/// needed to process those events. It is generic over the store type `S`,
/// allowing the same projection to work with any store that shares the
/// same `Id` and `Metadata` types.
///
/// `filters()` must be **pure and deterministic**: given the same
/// `instance_id`, it must always return the same filter set.
///
/// `init()` constructs a fresh instance from the instance identifier,
/// allowing instance-aware projections to capture their identity at
/// construction time rather than inferring it from the first event.
// ANCHOR: projection_trait
pub trait Projection: Sized {
    /// Stable identifier for this projection type, used for snapshot storage.
    const KIND: &'static str;

    /// Aggregate identifier type this subscriber is compatible with.
    type Id;
    /// Instance identifier for this subscriber.
    ///
    /// For singleton subscribers use `()`.
    type InstanceId;
    /// Metadata type expected by this subscriber's handlers.
    type Metadata;

    /// Construct a fresh instance from the instance identifier.
    ///
    /// For singleton projections (`InstanceId = ()`), this typically
    /// delegates to `Self::default()`. For instance projections, this
    /// captures the instance identifier at construction time.
    fn init(instance_id: &Self::InstanceId) -> Self;

    /// Build the filter set and handler map for this subscriber.
    fn filters<S>(instance_id: &Self::InstanceId) -> Filters<S, Self>
    where
        S: EventStore<Id = Self::Id, Metadata = Self::Metadata>;
}
// ANCHOR_END: projection_trait

/// Envelope context handed to a projection for each event.
///
/// The context contains store-level information about the event without
/// polluting the pure domain event payload.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct EventContext<'a, Id, M> {
    /// The aggregate type that emitted the event.
    pub aggregate_kind: &'a str,
    /// The aggregate instance identifier that emitted the event.
    pub aggregate_id: &'a Id,
    /// The event type identifier.
    pub event_kind: &'a str,
    /// Infrastructure metadata supplied when the event was committed.
    pub metadata: &'a M,
}

impl<'a, Id, M> EventContext<'a, Id, M> {
    /// Construct an event context.
    #[must_use]
    pub const fn new(
        aggregate_kind: &'a str,
        aggregate_id: &'a Id,
        event_kind: &'a str,
        metadata: &'a M,
    ) -> Self {
        Self {
            aggregate_kind,
            aggregate_id,
            event_kind,
            metadata,
        }
    }

    pub(crate) fn from_stored<Pos, Data>(stored: &'a StoredEvent<Id, Pos, Data, M>) -> Self {
        Self::new(
            &stored.aggregate_kind,
            &stored.aggregate_id,
            &stored.kind,
            &stored.metadata,
        )
    }
}

/// Apply an event to a projection with access to envelope context.
///
/// Implementations receive event context, the pure domain event, and metadata
/// supplied by the backing store through [`EventContext::metadata`].
///
/// ```ignore
/// impl ApplyProjection<InventoryAdjusted> for InventoryReport {
///     fn apply_projection(&mut self, ctx: EventContext<'_, Self::Id, Self::Metadata>, event: &InventoryAdjusted) {
///         let stats = self.products.entry(ctx.aggregate_id.clone()).or_default();
///         stats.quantity += event.delta;
///     }
/// }
/// ```
// ANCHOR: apply_projection_trait
pub trait ApplyProjection<E>: Projection {
    fn apply_projection(&mut self, ctx: EventContext<'_, Self::Id, Self::Metadata>, event: &E);
}
// ANCHOR_END: apply_projection_trait

/// Errors that can occur when rebuilding a projection.
#[derive(Debug, Error)]
pub enum ProjectionError<StoreError>
where
    StoreError: std::error::Error + 'static,
{
    #[error("failed to load events: {0}")]
    Store(#[source] StoreError),
    #[error("failed to decode event: {0}")]
    EventDecode(#[source] EventDecodeError<StoreError>),
    /// An aggregate's stream starts, or would start, with an event that can't
    /// create it. With `#[derive(Aggregate)]`, that is any event missing from
    /// `create(...)`.
    #[error("event `{event_kind}` cannot start a stream of aggregate `{aggregate_kind}`")]
    NotACreationEvent {
        /// The aggregate being built.
        aggregate_kind: &'static str,
        /// The first event in the stream.
        event_kind: String,
    },
}

/// Internal error type for event handler closures.
///
/// Wraps both store-level I/O errors and event decode errors so that handler
/// closures can return a single error type.
#[derive(Debug)]
pub(crate) enum HandlerError<StoreError> {
    /// Failed to decode the raw stored event into the concrete event type.
    EventDecode(EventDecodeError<StoreError>),
    /// Store returned an error while decoding.
    Store(StoreError),
}

impl<StoreError> From<StoreError> for HandlerError<StoreError> {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl<StoreError> HandlerError<StoreError> {
    /// Collapse into an [`EventDecodeError`]; a store-level failure here is a
    /// decode failure (the store errored while decoding the stored event).
    pub(crate) fn into_decode_error(self) -> EventDecodeError<StoreError> {
        match self {
            Self::EventDecode(error) => error,
            Self::Store(error) => EventDecodeError::Store(error),
        }
    }
}

/// Type alias for event handler closures used by [`Filters`].
pub(crate) type EventHandler<P, S> = Box<
    dyn Fn(
            &mut P,
            &StoredEvent<
                <S as EventStore>::Id,
                <S as EventStore>::Position,
                <S as EventStore>::Data,
                <S as EventStore>::Metadata,
            >,
            &S,
        ) -> Result<(), HandlerError<<S as EventStore>::Error>>
        + Send
        + Sync,
>;

/// One handler per event type, with every filter registered for that type.
struct Route<S: EventStore, H> {
    event_type: TypeId,
    filters: Vec<EventFilter<S::Id, S::Position>>,
    handler: H,
}

/// The handlers of a projection or reactor, and the events each one receives.
///
/// Handlers are identified by the event type they decode, so overlapping
/// filters for one type still deliver an event to its handler once.
pub(crate) struct Routes<S: EventStore, H>(Vec<Route<S, H>>);

impl<S: EventStore, H> Routes<S, H> {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }

    /// Send events matching any of `filters` to the handler for `E`.
    pub(crate) fn add<E: 'static>(
        &mut self,
        filters: impl IntoIterator<Item = EventFilter<S::Id, S::Position>>,
        handler: H,
    ) {
        let event_type = TypeId::of::<E>();
        if let Some(route) = self.0.iter_mut().find(|r| r.event_type == event_type) {
            route.filters.extend(filters);
        } else {
            self.0.push(Route {
                event_type,
                filters: filters.into_iter().collect(),
                handler,
            });
        }
    }

    /// The filters to load or subscribe with.
    pub(crate) fn event_filters(&self) -> Vec<EventFilter<S::Id, S::Position>> {
        self.0.iter().flat_map(|r| &r.filters).cloned().collect()
    }

    /// The handlers that receive `event`, in registration order.
    pub(crate) fn handlers_for<'a>(
        &'a self,
        event: &'a StoredEvent<S::Id, S::Position, S::Data, S::Metadata>,
    ) -> impl Iterator<Item = &'a H> {
        self.0
            .iter()
            .filter(|r| r.filters.iter().any(|filter| filter.selects(event)))
            .map(|r| &r.handler)
    }
}

/// Combined filter configuration and handler map for a subscriber.
///
/// `Filters` captures both the event filters (which events to load) and the
/// handler closures (how to apply them). It is parameterised by the store
/// type `S` to enable store-mediated decoding.
///
/// An event goes to the [`ApplyProjection<E>`] impl of every registered event
/// type `E` with a matching filter, once each. Overlapping filters for the same
/// `E` do not apply an event twice.
pub struct Filters<S, P>
where
    S: EventStore,
{
    pub(crate) routes: Routes<S, EventHandler<P, S>>,
}

impl<S, P> Default for Filters<S, P>
where
    S: EventStore,
    P: Projection<Id = S::Id, Metadata = S::Metadata>,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<S, P> Filters<S, P>
where
    S: EventStore,
    P: Projection<Id = S::Id, Metadata = S::Metadata>,
{
    /// Create an empty filter set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            routes: Routes::new(),
        }
    }

    /// Register the handler for a single domain event type.
    fn push_domain_event<E>(&mut self, filter: EventFilter<S::Id, S::Position>)
    where
        E: DomainEvent + serde::de::DeserializeOwned + 'static,
        P: ApplyProjection<E>,
    {
        self.routes.add::<E>(
            [filter],
            Box::new(|proj, stored, store| {
                let event: E = store.decode_event(stored)?;
                ApplyProjection::apply_projection(proj, EventContext::from_stored(stored), &event);
                Ok(())
            }),
        );
    }

    /// Register the handler for a [`ProjectionEvent`] sum type, with one filter
    /// per event kind.
    fn push_projection_event<E>(
        &mut self,
        filter: impl Fn(&'static str) -> EventFilter<S::Id, S::Position>,
    ) where
        E: ProjectionEvent + 'static,
        P: ApplyProjection<E>,
    {
        self.routes.add::<E>(
            E::EVENT_KINDS.iter().map(|kind| filter(kind)),
            Box::new(|proj, stored, store| {
                let event = E::from_stored(stored, store).map_err(HandlerError::EventDecode)?;
                ApplyProjection::apply_projection(proj, EventContext::from_stored(stored), &event);
                Ok(())
            }),
        );
    }

    /// Subscribe to a specific event type globally (all aggregates).
    #[must_use]
    pub fn event<E>(mut self) -> Self
    where
        E: DomainEvent + serde::de::DeserializeOwned + 'static,
        P: ApplyProjection<E>,
    {
        self.push_domain_event::<E>(EventFilter::for_event(E::KIND));
        self
    }

    /// Subscribe to all event kinds supported by a [`ProjectionEvent`] sum
    /// type across all aggregates.
    #[must_use]
    pub fn events<E>(mut self) -> Self
    where
        E: ProjectionEvent + 'static,
        P: ApplyProjection<E>,
    {
        self.push_projection_event::<E>(EventFilter::for_event);
        self
    }

    /// Subscribe to a specific event type from a specific aggregate instance.
    ///
    /// The instance is named by the aggregate's own id type, which is projected
    /// onto the store's raw key via [`StorageKey`] — mirroring the command-side
    /// repository methods, so an aggregate that keys on a domain newtype scopes
    /// exactly as it writes.
    #[must_use]
    pub fn event_for<A, E>(mut self, aggregate_id: &A::Id) -> Self
    where
        A: Aggregate,
        A::Id: StorageKey<S::Id>,
        E: DomainEvent + serde::de::DeserializeOwned + 'static,
        P: ApplyProjection<E>,
    {
        self.push_domain_event::<E>(EventFilter::for_aggregate(
            E::KIND,
            A::KIND,
            aggregate_id.to_key(),
        ));
        self
    }

    /// Subscribe to all events from a specific aggregate instance.
    ///
    /// The instance is named by the aggregate's own id type (see
    /// [`event_for`](Self::event_for)).
    #[must_use]
    pub fn events_for<A>(mut self, aggregate_id: &A::Id) -> Self
    where
        A: Aggregate,
        A::Id: StorageKey<S::Id>,
        A::Event: ProjectionEvent + 'static,
        P: ApplyProjection<A::Event>,
    {
        let aggregate_id = aggregate_id.to_key();
        self.push_projection_event::<A::Event>(move |kind| {
            EventFilter::for_aggregate(kind, A::KIND, aggregate_id.clone())
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, io};

    use super::*;

    #[test]
    fn error_display_store_mentions_loading() {
        let error: ProjectionError<io::Error> =
            ProjectionError::Store(io::Error::new(io::ErrorKind::NotFound, "not found"));
        let msg = error.to_string();
        assert!(msg.contains("failed to load events"));
        assert!(error.source().is_some());
    }
}
