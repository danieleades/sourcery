//! Read-side primitives.
//!
//! Projections rebuild query models from streams of stored events. This module
//! provides the projection trait, event application hooks via
//! [`ApplyProjection`], and the [`Filters`] builder that wires everything
//! together.
use std::{any::TypeId, collections::BTreeSet, fmt::Display};

use serde::Serialize;

use crate::{
    aggregate::Aggregate,
    event,
    event::{DomainEvent, Uuid},
    key::StorageKey,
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
    /// Identifies this projection's snapshots, together with its
    /// [`filters`](Self::filters).
    ///
    /// Changing the filters rebuilds the projection from the first event. If
    /// you change how events are applied, or what [`init`](Self::init) returns,
    /// change this too. Otherwise the projection resumes from state that the
    /// old code built.
    const KIND: &'static str;

    /// Aggregate identifier type this subscriber is compatible with.
    type AggregateId;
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
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>;
}
// ANCHOR_END: projection_trait

/// What a projection's snapshot is saved under, together with its
/// [`KIND`](Projection::KIND).
///
/// A snapshot only holds the events that the projection's filters selected, so
/// it is of no use once they change. Each set of filters therefore has
/// snapshots of its own.
// ANCHOR: snapshot_id
#[derive(Debug, Eq, PartialEq, Hash, Serialize)]
#[non_exhaustive]
pub struct SnapshotId<'a, Id> {
    /// Which instance of the projection this is.
    pub instance_id: &'a Id,
    /// A hash of the projection's [`filters`](Projection::filters).
    ///
    /// Their order and any duplicates make no difference.
    pub revision: Uuid,
}
// ANCHOR_END: snapshot_id

impl<'a, Id> SnapshotId<'a, Id> {
    /// The id for an instance of `P` that reads from event store `S`.
    ///
    /// Different aggregate ids must display differently, as they do for all
    /// ordinary id types.
    #[must_use]
    pub fn new<P, S>(instance_id: &'a Id) -> Self
    where
        P: Projection<InstanceId = Id>,
        S: event::Store<Id = P::AggregateId, Metadata = P::Metadata>,
        S::Id: Display,
    {
        Self {
            instance_id,
            revision: revision(&P::filters::<S>(instance_id).routes.event_filters()),
        }
    }
}

fn revision<Id: Display, Pos>(filters: &[event::Filter<Id, Pos>]) -> Uuid {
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
    Uuid::new_v5(&Uuid::nil(), &selected)
}

/// Envelope context handed to a projection for each event.
///
/// The context contains store-level information about the event without
/// polluting the pure domain event payload.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct EventContext<'a, Id, M> {
    /// Identifies this event, and stays the same if it is delivered again.
    pub event_id: Uuid,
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
        event_id: Uuid,
        aggregate_kind: &'a str,
        aggregate_id: &'a Id,
        event_kind: &'a str,
        metadata: &'a M,
    ) -> Self {
        Self {
            event_id,
            aggregate_kind,
            aggregate_id,
            event_kind,
            metadata,
        }
    }

    pub(crate) fn from_stored<Pos, Data>(stored: &'a event::Envelope<Id, Pos, Data, M>) -> Self {
        Self::new(
            stored.id,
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
///     fn apply_projection(&mut self, ctx: EventContext<'_, Self::AggregateId, Self::Metadata>, event: &InventoryAdjusted) {
///         let stats = self.products.entry(ctx.aggregate_id.clone()).or_default();
///         stats.quantity += event.delta;
///     }
/// }
/// ```
// ANCHOR: apply_projection_trait
pub trait ApplyProjection<E>: Projection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &E,
    );
}
// ANCHOR_END: apply_projection_trait

/// Errors that can occur when rebuilding a projection.
#[derive(Debug, thiserror::Error)]
pub enum Error<StoreError>
where
    StoreError: std::error::Error + 'static,
{
    #[error("failed to load events: {0}")]
    Store(#[source] StoreError),
    #[error("failed to decode event: {0}")]
    EventDecode(#[source] event::DecodeError<StoreError>),
}

/// Internal error type for event handler closures.
///
/// Wraps both store-level I/O errors and event decode errors so that handler
/// closures can return a single error type.
#[derive(Debug)]
pub(crate) enum HandlerError<StoreError> {
    /// Failed to decode the raw stored event into the concrete event type.
    EventDecode(event::DecodeError<StoreError>),
    /// Store returned an error while decoding.
    Store(StoreError),
}

impl<StoreError> From<StoreError> for HandlerError<StoreError> {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl<StoreError> HandlerError<StoreError> {
    /// Collapse into an [`event::DecodeError`]; a store-level failure here is a
    /// decode failure (the store errored while decoding the stored event).
    pub(crate) fn into_decode_error(self) -> event::DecodeError<StoreError> {
        match self {
            Self::EventDecode(error) => error,
            Self::Store(error) => event::DecodeError::Store(error),
        }
    }
}

/// Type alias for event handler closures used by [`Filters`].
pub(crate) type EventHandler<P, S> = Box<
    dyn Fn(
            &mut P,
            &event::Envelope<
                <S as event::Store>::Id,
                <S as event::Store>::Position,
                <S as event::Store>::Data,
                <S as event::Store>::Metadata,
            >,
            &S,
        ) -> Result<(), HandlerError<<S as event::Store>::Error>>
        + Send
        + Sync,
>;

/// One handler per event type, with every filter registered for that type.
struct Route<S: event::Store, H> {
    event_type: TypeId,
    filters: Vec<event::Filter<S::Id, S::Position>>,
    handler: H,
}

/// The handlers of a projection or reactor, and the events each one receives.
///
/// Handlers are identified by the event type they decode, so overlapping
/// filters for one type still deliver an event to its handler once.
pub(crate) struct Routes<S: event::Store, H>(Vec<Route<S, H>>);

impl<S: event::Store, H> Routes<S, H> {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }

    /// Send events matching any of `filters` to the handler for `E`.
    pub(crate) fn add<E: 'static>(
        &mut self,
        filters: impl IntoIterator<Item = event::Filter<S::Id, S::Position>>,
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
    pub(crate) fn event_filters(&self) -> Vec<event::Filter<S::Id, S::Position>> {
        self.0.iter().flat_map(|r| &r.filters).cloned().collect()
    }

    /// The handlers that receive `event`, in registration order.
    pub(crate) fn handlers_for<'a>(
        &'a self,
        event: &'a event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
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
    S: event::Store,
{
    pub(crate) routes: Routes<S, EventHandler<P, S>>,
}

impl<S, P> Default for Filters<S, P>
where
    S: event::Store,
    P: Projection<AggregateId = S::Id, Metadata = S::Metadata>,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<S, P> Filters<S, P>
where
    S: event::Store,
    P: Projection<AggregateId = S::Id, Metadata = S::Metadata>,
{
    /// Create an empty filter set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            routes: Routes::new(),
        }
    }

    /// Register the handler for a single domain event type.
    fn push_domain_event<E>(&mut self, filter: event::Filter<S::Id, S::Position>)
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

    /// Register the handler for an [`event::Decode`] sum type.
    fn push_projection_event<E>(
        &mut self,
        filters: impl IntoIterator<Item = event::Filter<S::Id, S::Position>>,
    ) where
        E: event::Decode + 'static,
        P: ApplyProjection<E>,
    {
        self.routes.add::<E>(
            filters,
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
        self.push_domain_event::<E>(event::Filter::for_event(E::KIND));
        self
    }

    /// Subscribe to all event kinds supported by an [`event::Decode`] sum
    /// type across all aggregates.
    ///
    /// Other kinds of event are skipped, even from the same aggregates.
    #[must_use]
    pub fn events<E>(mut self) -> Self
    where
        E: event::Decode + 'static,
        P: ApplyProjection<E>,
    {
        self.push_projection_event::<E>(
            E::KINDS.iter().map(|kind| event::Filter::for_event(*kind)),
        );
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
        self.push_domain_event::<E>(event::Filter::for_aggregate(
            E::KIND,
            A::KIND,
            aggregate_id.to_key(),
        ));
        self
    }

    /// Subscribe to all events from a specific aggregate instance.
    ///
    /// An event that the aggregate doesn't list is an error, as it is when
    /// loading the aggregate.
    ///
    /// The instance is named by the aggregate's own id type (see
    /// [`event_for`](Self::event_for)).
    #[must_use]
    pub fn events_for<A>(mut self, aggregate_id: &A::Id) -> Self
    where
        A: Aggregate,
        A::Id: StorageKey<S::Id>,
        A::Event: event::Decode + 'static,
        P: ApplyProjection<A::Event>,
    {
        self.push_projection_event::<A::Event>([event::Filter::for_stream(
            A::KIND,
            aggregate_id.to_key(),
        )]);
        self
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, io};

    use super::*;

    /// If this fails, upgrading the library would discard every projection
    /// snapshot.
    #[test]
    fn snapshot_id_is_stable() {
        let filters: [event::Filter<&str>; 3] = [
            event::Filter::for_event("added"),
            event::Filter::for_aggregate("removed", "counter", "c1"),
            event::Filter::for_stream("order", "o1"),
        ];
        let id = SnapshotId {
            instance_id: &"i1",
            revision: revision(&filters),
        };
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            r#"{"instance_id":"i1","revision":"2a3a6ff3-7ffc-55f0-841f-05585ce1d2a4"}"#
        );
    }

    #[test]
    fn revision_ignores_order_and_duplicates() {
        let a: event::Filter<String> = event::Filter::for_event("a");
        let b = event::Filter::for_event("b");
        assert_eq!(
            revision(&[a.clone(), b.clone()]),
            revision(&[b.clone(), a, b])
        );
    }

    #[test]
    fn revision_depends_on_every_part_of_a_filter() {
        let filters: [Vec<event::Filter<&str>>; 9] = [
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
        let revisions: BTreeSet<_> = filters.iter().map(|filters| revision(filters)).collect();
        assert_eq!(revisions.len(), filters.len());
    }

    #[test]
    fn error_display_store_mentions_loading() {
        let error: Error<io::Error> =
            Error::Store(io::Error::new(io::ErrorKind::NotFound, "not found"));
        let msg = error.to_string();
        assert!(msg.contains("failed to load events"));
        assert!(error.source().is_some());
    }
}
