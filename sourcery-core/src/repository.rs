//! Command execution and aggregate lifecycle management.
//!
//! The [`Repository`] orchestrates the core event sourcing workflow:
//!
//! 1. Load aggregate state by replaying events
//! 2. Execute creation/existing commands via
//!    [`HandleCreate<C>`](crate::aggregate::HandleCreate) /
//!    [`Handle<C>`](crate::aggregate::Handle)
//! 3. Persist resulting events transactionally
//! 4. Load projections from event streams
//!
//! # Quick Example
//!
//! ```ignore
//! let repo = Repository::new(store);
//!
//! // Create stream
//! repo.create::<Account, OpenAccount>(&id, &open, &metadata)
//!     .await?;
//!
//! // Execute command on existing stream
//! repo.update::<Account, Deposit>(&id, &deposit, &metadata)
//!     .await?;
//!
//! // Load aggregate state
//! let account: Account = repo.load(&id).await?;
//!
//! // Load a projection
//! let report = repo.load_projection::<Report>(&()).await?;
//! ```
//!
//! See the [quickstart example](https://github.com/danieleades/sourcery/blob/main/examples/quickstart.rs)
//! for a complete working example.

use std::{collections::HashMap, convert::Infallible, marker::PhantomData};

use nonempty::NonEmpty;
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::{
    aggregate::{Aggregate, Handle, HandleCreate},
    concurrency::{ConcurrencyConflict, ConcurrencyStrategy, Optimistic, Unchecked},
    event::{EventKind, ProjectionEvent},
    key::StorageKey,
    projection::{Projection, ProjectionError},
    reactor::{Reactor, ReactorBuilder},
    snapshot::{OfferSnapshotError, Snapshot, SnapshotOffer, SnapshotStore},
    store::{
        CommitError, Committed, EventFilter, EventStore, GloballyOrderedStore,
        OptimisticCommitError, StoredEvents,
    },
    subscription::{ConsistencyToken, SubscribableStore, SubscriptionBuilder},
};

/// Internal alias for aggregate load/replay failures.
type LoadError<S> = ProjectionError<<S as EventStore>::Error>;
/// Internal alias for store-backed event decode failures.
type EventDecodeError<S> = crate::event::EventDecodeError<<S as EventStore>::Error>;
/// Internal representation of a rebuilt aggregate and its latest position.
type RebuiltAggregate<A, S> = Option<(A, <S as EventStore>::Position)>;

/// Lifecycle mismatch when executing a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LifecycleError {
    /// Returned by [`Repository::update`] when no events exist for the given
    /// aggregate ID.
    #[error("aggregate not found")]
    AggregateNotFound,
    /// Returned by [`Repository::create`] when the aggregate stream already
    /// exists (i.e., at least one event has been committed for that ID).
    #[error("aggregate already exists")]
    AggregateAlreadyExists,
}

/// Error type for command execution across all repository modes.
#[derive(Debug, Error)]
pub enum CommandError<AggregateError, ConcurrencyError, StoreError, SnapshotError>
where
    ConcurrencyError: std::error::Error + 'static,
    StoreError: std::error::Error + 'static,
    SnapshotError: std::error::Error + 'static,
{
    #[error("aggregate rejected command: {0}")]
    Aggregate(AggregateError),
    #[error(transparent)]
    Lifecycle(LifecycleError),
    #[error(transparent)]
    Concurrency(ConcurrencyError),
    #[error("failed to rebuild aggregate state: {0}")]
    Projection(#[source] ProjectionError<StoreError>),
    #[error("failed to persist events: {0}")]
    Store(#[source] StoreError),
    #[error("snapshot operation failed: {0}")]
    Snapshot(#[source] SnapshotError),
}

#[doc(hidden)]
pub enum CommitPolicyError<C, S> {
    /// Commit failed due to optimistic version mismatch.
    Concurrency(C),
    /// Commit failed due to store or serialisation error.
    Store(S),
}

/// Outcome of [`CommitPolicy::commit`].
#[doc(hidden)]
pub type CommitPolicyResult<S, C> =
    Result<Committed<<S as EventStore>::Position>, CommitPolicyError<C, <S as EventStore>::Error>>;

#[doc(hidden)]
pub trait CommitPolicy<S: EventStore>: private::Sealed {
    /// Concurrency error emitted by this commit strategy.
    type ConcurrencyError: std::error::Error + 'static;

    /// Persist a batch of events with strategy-specific concurrency handling.
    fn commit<E>(
        store: &S,
        kind: &str,
        id: &S::Id,
        expected: Option<S::Position>,
        events: NonEmpty<E>,
        metadata: &S::Metadata,
    ) -> impl std::future::Future<Output = CommitPolicyResult<S, Self::ConcurrencyError>> + Send
    where
        E: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone;
}

#[doc(hidden)]
pub trait SnapshotPolicy<S: EventStore, A: Aggregate>: private::Sealed {
    /// Snapshot-layer error type for this policy.
    type SnapshotError: std::error::Error + 'static;
    /// Precomputed snapshot payload representation.
    type Prepared;

    /// Load the snapshot baseline for an aggregate, if available.
    fn load_base(
        &self,
        kind: &str,
        id: &S::Id,
    ) -> impl std::future::Future<Output = Option<(A, S::Position)>> + Send;

    /// Prepare snapshot state after appending events to an existing aggregate.
    fn prepare_snapshot_from_existing(
        &self,
        aggregate: A,
        events: &NonEmpty<A::Event>,
    ) -> Self::Prepared;

    /// Prepare snapshot state when creating a new aggregate stream.
    fn prepare_snapshot_from_new(&self, events: &NonEmpty<A::Event>) -> Self::Prepared;

    /// Offer a prepared snapshot payload to the underlying snapshot store.
    fn offer_snapshot(
        &self,
        kind: &str,
        id: &S::Id,
        events_since_snapshot: u64,
        new_position: &S::Position,
        prepared: Self::Prepared,
    ) -> impl std::future::Future<Output = Result<(), Self::SnapshotError>> + Send;
}

/// Internal aggregate load result enriched with version/snapshot counters.
struct LoadedAggregate<A, Pos> {
    /// Rebuilt aggregate state after replay.
    aggregate: A,
    /// Latest stream position used for optimistic commits.
    version: Option<Pos>,
    /// Number of events replayed since the last snapshot baseline.
    events_since_snapshot: u64,
}

/// Build aggregate-scoped filters for every event kind in `E`.
fn aggregate_event_filters<S, E>(
    aggregate_kind: &str,
    aggregate_id: &S::Id,
    after: Option<&S::Position>,
) -> Vec<EventFilter<S::Id, S::Position>>
where
    S: EventStore,
    E: ProjectionEvent,
{
    E::EVENT_KINDS
        .iter()
        .map(|kind| {
            let mut filter =
                EventFilter::for_aggregate(*kind, aggregate_kind, aggregate_id.clone());
            if let Some(position) = after {
                filter = filter.after(position.clone());
            }
            filter
        })
        .collect()
}

/// Replay stored events into an existing aggregate state value.
fn apply_stored_events<A, S>(
    aggregate: &mut A,
    store: &S,
    events: &StoredEvents<S::Id, S::Position, S::Data, S::Metadata>,
) -> Result<Option<S::Position>, crate::event::EventDecodeError<S::Error>>
where
    S: EventStore,
    S::Position: Clone,
    A: Aggregate,
    A::Event: ProjectionEvent,
{
    let mut last_event_position: Option<S::Position> = None;

    for stored in events {
        let event = A::Event::from_stored(stored, store)?;
        aggregate.apply(&event);
        last_event_position = Some(stored.position());
    }

    Ok(last_event_position)
}

/// Build an aggregate from scratch using the first event's `create` constructor
/// then applying subsequent events.
///
/// Returns `None` if the event list is empty (aggregate does not yet exist).
fn create_from_stored_events<A, S>(
    store: &S,
    events: &StoredEvents<S::Id, S::Position, S::Data, S::Metadata>,
) -> Result<RebuiltAggregate<A, S>, EventDecodeError<S>>
where
    A: Aggregate,
    A::Event: ProjectionEvent,
    S: EventStore,
    S::Position: Clone,
{
    let mut aggregate: Option<A> = None;
    let mut last_position: Option<S::Position> = None;

    for stored in events {
        let event = A::Event::from_stored(stored, store)?;
        match aggregate.as_mut() {
            Some(agg) => agg.apply(&event),
            None => aggregate = Some(A::create(&event)),
        }
        last_position = Some(stored.position());
    }

    Ok(aggregate.zip(last_position))
}

/// Build aggregate state from newly emitted events (before persistence).
fn create_from_new_events<A>(events: &NonEmpty<A::Event>) -> A
where
    A: Aggregate,
{
    let mut iter = events.iter();
    let first = iter
        .next()
        .expect("NonEmpty guarantees at least one event when creating aggregate");
    let mut aggregate = A::create(first);
    for event in iter {
        aggregate.apply(event);
    }
    aggregate
}

/// Replay projection events using the projection's registered handlers.
fn replay_projection_events<P, S>(
    projection: &mut P,
    events: &StoredEvents<S::Id, S::Position, S::Data, S::Metadata>,
    handlers: &HashMap<&'static str, crate::projection::EventHandler<P, S>>,
    store: &S,
) -> Result<Option<S::Position>, ProjectionError<S::Error>>
where
    S: EventStore,
    S::Position: Clone,
    P: Projection<Id = S::Id, Metadata = S::Metadata>,
{
    let mut last_position = None;

    for stored in events {
        let kind = stored.kind();

        if let Some(handler) = handlers.get(kind) {
            (handler)(projection, stored, store)
                .map_err(|error| ProjectionError::EventDecode(error.into_decode_error()))?;
        }
        last_position = Some(stored.position());
    }

    Ok(last_position)
}

/// Snapshot-enabled repository mode wrapper.
///
/// This is an implementation detail of [`Repository`]'s type-state pattern for
/// snapshot support. You should never construct this type directly.
///
/// # Usage
///
/// Enable snapshots via [`Repository::with_snapshots()`]:
///
/// ```ignore
/// let repo = Repository::new(store)
///     .with_snapshots(snapshot_store);
/// ```
#[derive(Clone)]
pub struct Snapshots<SS>(
    /// The underlying snapshot store implementation.
    ///
    /// This field is public for trait implementation purposes only.
    /// Do not access it directly.
    #[doc(hidden)]
    pub SS,
);

impl<Id, SS> SnapshotStore<Id> for Snapshots<SS>
where
    Id: Send + Sync + 'static,
    SS: SnapshotStore<Id>,
{
    type Error = SS::Error;
    type Position = SS::Position;

    async fn load<T>(
        &self,
        kind: &str,
        id: &Id,
    ) -> Result<Option<Snapshot<Self::Position, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        self.0.load(kind, id).await
    }

    async fn offer_snapshot<CE, T, Create>(
        &self,
        kind: &str,
        id: &Id,
        events_since_last_snapshot: u64,
        create_snapshot: Create,
    ) -> Result<SnapshotOffer, OfferSnapshotError<Self::Error, CE>>
    where
        CE: std::error::Error + Send + Sync + 'static,
        T: Serialize,
        Create: FnOnce() -> Result<Snapshot<Self::Position, T>, CE> + Send,
    {
        self.0
            .offer_snapshot(kind, id, events_since_last_snapshot, create_snapshot)
            .await
    }
}

mod private {
    /// Sealed marker used to constrain type-state policies.
    pub trait Sealed {}

    impl Sealed for crate::concurrency::Unchecked {}
    impl Sealed for crate::concurrency::Optimistic {}
    impl<Pos> Sealed for crate::snapshot::NoSnapshots<Pos> {}
    impl<SS> Sealed for super::Snapshots<SS> {}
}

impl<S> CommitPolicy<S> for Unchecked
where
    S: EventStore,
{
    type ConcurrencyError = Infallible;

    async fn commit<E>(
        store: &S,
        kind: &str,
        id: &S::Id,
        _expected: Option<S::Position>,
        events: NonEmpty<E>,
        metadata: &S::Metadata,
    ) -> CommitPolicyResult<S, Self::ConcurrencyError>
    where
        E: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone,
    {
        store
            .commit_events(kind, id, events, metadata)
            .await
            .map_err(|e| match e {
                CommitError::Store(err) | CommitError::Serialization { source: err, .. } => {
                    CommitPolicyError::Store(err)
                }
            })
    }
}

impl<S> CommitPolicy<S> for Optimistic
where
    S: EventStore,
{
    type ConcurrencyError = ConcurrencyConflict<S::Position>;

    async fn commit<E>(
        store: &S,
        kind: &str,
        id: &S::Id,
        expected: Option<S::Position>,
        events: NonEmpty<E>,
        metadata: &S::Metadata,
    ) -> CommitPolicyResult<S, Self::ConcurrencyError>
    where
        E: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone,
    {
        store
            .commit_events_optimistic(kind, id, expected, events, metadata)
            .await
            .map_err(|e| match e {
                OptimisticCommitError::Conflict(conflict) => {
                    CommitPolicyError::Concurrency(conflict)
                }
                OptimisticCommitError::Store(err)
                | OptimisticCommitError::Serialization { source: err, .. } => {
                    CommitPolicyError::Store(err)
                }
            })
    }
}

impl<S, A> SnapshotPolicy<S, A> for crate::snapshot::NoSnapshots<S::Position>
where
    S: EventStore,
    A: Aggregate,
{
    type Prepared = ();
    type SnapshotError = Infallible;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "async keeps this no-op implementation equivalent to the trait future contract; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load_base(&self, _kind: &str, _id: &S::Id) -> Option<(A, S::Position)> {
        None
    }

    fn prepare_snapshot_from_existing(
        &self,
        _aggregate: A,
        _events: &NonEmpty<A::Event>,
    ) -> Self::Prepared {
    }

    fn prepare_snapshot_from_new(&self, _events: &NonEmpty<A::Event>) -> Self::Prepared {}

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "async keeps this no-op implementation equivalent to the trait future contract; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn offer_snapshot(
        &self,
        _kind: &str,
        _id: &S::Id,
        _events_since_snapshot: u64,
        _new_position: &S::Position,
        _prepared: Self::Prepared,
    ) -> Result<(), Self::SnapshotError> {
        Ok(())
    }
}

impl<S, A, SS> SnapshotPolicy<S, A> for Snapshots<SS>
where
    S: EventStore,
    A: Aggregate + Serialize + DeserializeOwned + Send,
    SS: SnapshotStore<S::Id, Position = S::Position>,
{
    type Prepared = A;
    type SnapshotError = SS::Error;

    async fn load_base(&self, kind: &str, id: &S::Id) -> Option<(A, S::Position)> {
        self.0
            .load::<A>(kind, id)
            .await
            .inspect_err(|e| {
                tracing::error!(
                    error = %e,
                    "failed to load snapshot, falling back to full replay"
                );
            })
            .ok()
            .flatten()
            .map(|snapshot| (snapshot.data, snapshot.position))
    }

    fn prepare_snapshot_from_existing(
        &self,
        mut aggregate: A,
        events: &NonEmpty<A::Event>,
    ) -> Self::Prepared {
        for event in events {
            aggregate.apply(event);
        }
        aggregate
    }

    fn prepare_snapshot_from_new(&self, events: &NonEmpty<A::Event>) -> Self::Prepared {
        create_from_new_events::<A>(events)
    }

    async fn offer_snapshot(
        &self,
        kind: &str,
        id: &S::Id,
        events_since_snapshot: u64,
        new_position: &S::Position,
        prepared: Self::Prepared,
    ) -> Result<(), Self::SnapshotError> {
        let offer_result = self.0.offer_snapshot(
            kind,
            id,
            events_since_snapshot,
            move || -> Result<Snapshot<S::Position, A>, Infallible> {
                Ok(Snapshot {
                    position: new_position.clone(),
                    data: prepared,
                })
            },
        );

        match offer_result.await {
            Ok(SnapshotOffer::Declined | SnapshotOffer::Stored)
            | Err(OfferSnapshotError::Create(_)) => Ok(()),
            Err(OfferSnapshotError::Snapshot(e)) => Err(e),
        }
    }
}

/// Repository type alias with optimistic concurrency and no snapshots.
///
/// This configuration provides version-checked writes without snapshot support.
/// It is equivalent to:
/// ```ignore
/// Repository<S, Optimistic, NoSnapshots<<S as EventStore>::Position>>
/// ```
///
/// # Example
///
/// ```ignore
/// use sourcery::{Repository, store::inmemory};
///
/// let store = inmemory::Store::new();
/// let repo: OptimisticRepository<_> = Repository::new(store);
/// ```
pub type OptimisticRepository<S> =
    Repository<S, Optimistic, crate::snapshot::NoSnapshots<<S as EventStore>::Position>>;

/// Repository type alias with unchecked concurrency and no snapshots.
///
/// This configuration skips version checking, allowing last-writer-wins
/// semantics. Use when concurrent writes are impossible or acceptable.
///
/// Equivalent to:
/// ```ignore
/// Repository<S, Unchecked, NoSnapshots<<S as EventStore>::Position>>
/// ```
pub type UncheckedRepository<S> =
    Repository<S, Unchecked, crate::snapshot::NoSnapshots<<S as EventStore>::Position>>;

/// Repository type alias with optimistic concurrency and snapshot support.
///
/// This configuration enables snapshot support for faster aggregate loading
/// with version-checked writes. Requires aggregate state to implement
/// `Serialize + DeserializeOwned`.
///
/// Equivalent to:
/// ```ignore
/// Repository<S, Optimistic, Snapshots<SS>>
/// ```
///
/// # Example
///
/// ```ignore
/// use sourcery::{Repository, store::inmemory, snapshot::inmemory};
///
/// let store = inmemory::Store::new();
/// let snapshot_store = inmemory::Store::every(100);
/// let repo: OptimisticSnapshotRepository<_, _> = Repository::new(store)
///     .with_snapshots(snapshot_store);
/// ```
pub type OptimisticSnapshotRepository<S, SS> = Repository<S, Optimistic, Snapshots<SS>>;

/// Command execution and aggregate lifecycle orchestrator.
///
/// Repository manages the complete event sourcing workflow: loading aggregates
/// by replaying events, executing commands through handlers, and persisting
/// resulting events transactionally.
///
/// # Usage
///
/// ```ignore
/// // Create repository
/// let repo = Repository::new(store);
///
/// // Create stream
/// repo.create::<Account, OpenAccount>(&id, &open, &metadata)
///     .await?;
///
/// // Execute command on existing stream
/// repo.update::<Account, Deposit>(&id, &deposit, &metadata)
///     .await?;
///
/// // Load aggregate state
/// let account: Account = repo.load(&id).await?;
///
/// // Load projections
/// let report = repo.load_projection::<InventoryReport>(&()).await?;
///
/// // Enable snapshots for faster loading
/// let repo_with_snaps = repo.with_snapshots(snapshot_store);
/// ```
///
/// # Type Aliases
///
/// Use these type aliases for common configurations:
///
/// - [`OptimisticRepository<S>`] - Version-checked writes, no snapshots
/// - [`UncheckedRepository<S>`] - Last-writer-wins, no snapshots
/// - [`OptimisticSnapshotRepository<S, SS>`] - Version-checked writes with
///   snapshots
///
/// # Concurrency Strategies
///
/// - **Optimistic** (default): Detects conflicts via version checking. Use
///   [`update_with_retry()`](Self::update_with_retry) to automatically retry on
///   conflicts.
/// - **Unchecked**: Last-writer-wins semantics. Use only when concurrent writes
///   are impossible or acceptable.
///
/// # See Also
///
/// - [quickstart example](https://github.com/danieleades/sourcery/blob/main/examples/quickstart.rs)
///   - Complete workflow
/// - [`create()`](Self::create) - Creation command execution
/// - [`update()`](Self::update) - Existing-stream command execution
/// - [`upsert()`](Self::upsert) - Create-or-update command execution
/// - [`load()`](Self::load) - Aggregate loading
/// - [`load_projection()`](Self::load_projection) - Projection loading
pub struct Repository<
    S,
    C = Optimistic,
    M = crate::snapshot::NoSnapshots<<S as EventStore>::Position>,
> where
    S: EventStore,
    C: ConcurrencyStrategy,
{
    pub(crate) store: S,
    snapshots: M,
    _concurrency: PhantomData<C>,
}

impl<S> Repository<S>
where
    S: EventStore,
{
    /// Construct a repository with optimistic concurrency and no snapshots.
    #[must_use]
    pub const fn new(store: S) -> Self {
        Self {
            store,
            snapshots: crate::snapshot::NoSnapshots::new(),
            _concurrency: PhantomData,
        }
    }
}

// A `Repository` owns no unique state: it is a façade over the store handle `S`
// and the snapshot-store handle `M`, plus a zero-sized concurrency marker.
// Clone is therefore a cheap handle-copy (another view of the *same* backends),
// like cloning the stores it wraps. Hand-written rather than derived so it does
// not demand `C: Clone` for the phantom marker. This lets a reactor capture a
// configured repository (`repo.clone()`) to issue commands, instead of
// reconstructing one from the bare store and losing its strategy/snapshot
// setup.
impl<S, C, M> Clone for Repository<S, C, M>
where
    S: EventStore + Clone,
    C: ConcurrencyStrategy,
    M: Clone,
{
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            snapshots: self.snapshots.clone(),
            _concurrency: PhantomData,
        }
    }
}

impl<S, M> Repository<S, Optimistic, M>
where
    S: EventStore,
{
    /// Disable optimistic concurrency checking for this repository.
    #[must_use]
    pub fn without_concurrency_checking(self) -> Repository<S, Unchecked, M> {
        Repository {
            store: self.store,
            snapshots: self.snapshots,
            _concurrency: PhantomData,
        }
    }
}

impl<S, C, M> Repository<S, C, M>
where
    S: EventStore,
    C: ConcurrencyStrategy,
{
    /// Access the underlying event store.
    #[must_use]
    pub const fn event_store(&self) -> &S {
        &self.store
    }

    /// Enable snapshot support for this repository.
    #[must_use]
    pub fn with_snapshots<SS>(self, snapshots: SS) -> Repository<S, C, Snapshots<SS>>
    where
        SS: SnapshotStore<S::Id, Position = S::Position>,
    {
        Repository {
            store: self.store,
            snapshots: Snapshots(snapshots),
            _concurrency: PhantomData,
        }
    }

    /// Load a projection by replaying events (one-shot query, no snapshots).
    ///
    /// Filter configuration is defined centrally in the projection's
    /// [`Projection`] implementation. The `instance_id` parameterises
    /// which events to load.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionError`] when the store fails to load events or when
    /// an event cannot be deserialised.
    #[tracing::instrument(
        skip(self, instance_id),
        fields(
            projection_type = std::any::type_name::<P>(),
        )
    )]
    pub async fn load_projection<P>(
        &self,
        instance_id: &P::InstanceId,
    ) -> Result<P, ProjectionError<S::Error>>
    where
        P: Projection<Id = S::Id, Metadata = S::Metadata>,
        P::InstanceId: Send + Sync,
        M: Sync,
    {
        tracing::debug!("loading projection");

        let filters = P::filters::<S>(instance_id);
        let (event_filters, handlers) = filters.into_event_filters(None);

        let events = self
            .store
            .load_events(&event_filters)
            .await
            .map_err(ProjectionError::Store)?;

        let mut projection = P::init(instance_id);
        let event_count = events.len();
        tracing::debug!(
            events_to_replay = event_count,
            "replaying events into projection"
        );

        let _ = replay_projection_events(&mut projection, &events, &handlers, &self.store)?;

        tracing::info!(events_applied = event_count, "projection loaded");
        Ok(projection)
    }

    /// Load an aggregate, using snapshots when configured.
    ///
    /// Returns `None` if no events exist for the given ID (the aggregate has
    /// not yet been created).
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionError`] if the store fails to load events or if an
    /// event cannot be decoded into the aggregate's event sum type.
    pub async fn load<A>(&self, id: &A::Id) -> Result<Option<A>, LoadError<S>>
    where
        A: Aggregate + Send,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent,
        M: SnapshotPolicy<S, A> + Sync,
    {
        let key = id.to_key();
        Ok(self.load_aggregate::<A>(&key).await?.map(|la| la.aggregate))
    }

    /// Load and rebuild an aggregate, returning enriched load metadata needed
    /// for command handling (version + snapshot event counter).
    async fn load_aggregate<A>(
        &self,
        id: &S::Id,
    ) -> Result<Option<LoadedAggregate<A, S::Position>>, LoadError<S>>
    where
        A: Aggregate + Send,
        A::Event: ProjectionEvent,
        M: SnapshotPolicy<S, A> + Sync,
    {
        let snapshot = self.snapshots.load_base(A::KIND, id).await;

        let filters = aggregate_event_filters::<S, A::Event>(
            A::KIND,
            id,
            snapshot.as_ref().map(|(_, pos)| pos),
        );

        let events = self
            .store
            .load_events(&filters)
            .await
            .map_err(ProjectionError::Store)?;

        if let Some((mut agg, snap_pos)) = snapshot {
            // Resume from snapshot; apply subsequent events.
            let last_event_pos = apply_stored_events::<A, S>(&mut agg, &self.store, &events)
                .map_err(ProjectionError::EventDecode)?;
            let version = last_event_pos.or(Some(snap_pos));
            return Ok(Some(LoadedAggregate {
                aggregate: agg,
                version,
                events_since_snapshot: events.len() as u64,
            }));
        }

        // No snapshot — build from events using create().
        match create_from_stored_events::<A, S>(&self.store, &events)
            .map_err(ProjectionError::EventDecode)?
        {
            None => Ok(None),
            Some((agg, pos)) => Ok(Some(LoadedAggregate {
                aggregate: agg,
                version: Some(pos),
                events_since_snapshot: events.len() as u64,
            })),
        }
    }

    /// Commit events to the store and, on success, offer a snapshot.
    ///
    /// `expected_version` is `None` for new streams and `Some(v)` for existing
    /// ones. `prepared_snapshot` is computed before this call so that snapshot
    /// serialisation does not happen inside the store's critical section.
    async fn persist_events<A>(
        &self,
        id: &S::Id,
        expected_version: Option<S::Position>,
        events_since_snapshot: u64,
        events: NonEmpty<A::Event>,
        prepared_snapshot: M::Prepared,
        metadata: &S::Metadata,
    ) -> Result<S::Position, CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>>
    where
        A: Aggregate,
        A::Event: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
    {
        let Committed {
            previous_version,
            last_position: new_position,
        } = C::commit::<A::Event>(
            &self.store,
            A::KIND,
            id,
            expected_version.clone(),
            events,
            metadata,
        )
        .await
        .map_err(|error| match error {
            CommitPolicyError::Concurrency(conflict) => CommandError::Concurrency(conflict),
            CommitPolicyError::Store(store_error) => CommandError::Store(store_error),
        })?;

        // Under `Unchecked`, another writer may have appended events since the
        // aggregate was loaded. The prepared state lacks them, so saving it at
        // `new_position` would hide them from every later load.
        if previous_version != expected_version {
            return Ok(new_position);
        }

        self.snapshots
            .offer_snapshot(
                A::KIND,
                id,
                events_since_snapshot,
                &new_position,
                prepared_snapshot,
            )
            .await
            .map_err(CommandError::Snapshot)?;

        Ok(new_position)
    }

    /// Persist new events produced from a creation command.
    ///
    /// This is the shared tail of [`create`](Self::create) and the creation
    /// branch of [`upsert`](Self::upsert).
    async fn finalize_create<A>(
        &self,
        id: &S::Id,
        events: NonEmpty<A::Event>,
        metadata: &S::Metadata,
    ) -> Result<S::Position, CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>>
    where
        A: Aggregate,
        A::Event: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
    {
        let total_events_since_snapshot = events.len() as u64;
        let prepared = self.snapshots.prepare_snapshot_from_new(&events);

        // Creation is a store-level new-stream commit regardless of the
        // repository's update concurrency strategy. A created stream must not
        // already exist, and that guarantee must be atomic with the append: an
        // `Unchecked` repository still gets last-writer-wins for *updates*, but
        // never a racy double-create (two concurrent creates both appending).
        // A conflict here therefore means the stream already exists.
        let new_position = self
            .store
            .commit_events_optimistic::<A::Event>(A::KIND, id, None, events, metadata)
            .await
            .map_err(|error| match error {
                OptimisticCommitError::Conflict(_) => {
                    CommandError::Lifecycle(LifecycleError::AggregateAlreadyExists)
                }
                OptimisticCommitError::Store(err)
                | OptimisticCommitError::Serialization { source: err, .. } => {
                    CommandError::Store(err)
                }
            })?
            .last_position;

        self.snapshots
            .offer_snapshot(
                A::KIND,
                id,
                total_events_since_snapshot,
                &new_position,
                prepared,
            )
            .await
            .map_err(CommandError::Snapshot)?;

        Ok(new_position)
    }

    /// Persist events produced by handling a command against an existing
    /// aggregate.
    ///
    /// This is the shared tail of [`update`](Self::update) and the update
    /// branch of [`upsert`](Self::upsert).
    async fn finalize_update<A>(
        &self,
        id: &S::Id,
        aggregate: A,
        version: Option<S::Position>,
        events_since_snapshot: u64,
        events: NonEmpty<A::Event>,
        metadata: &S::Metadata,
    ) -> Result<S::Position, CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>>
    where
        A: Aggregate,
        A::Event: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
    {
        let total_events_since_snapshot = events_since_snapshot + events.len() as u64;
        let prepared = self
            .snapshots
            .prepare_snapshot_from_existing(aggregate, &events);
        self.persist_events::<A>(
            id,
            version,
            total_events_since_snapshot,
            events,
            prepared,
            metadata,
        )
        .await
    }

    /// Execute a creation command, initialising a new aggregate stream.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] when the aggregate rejects the command, events
    /// cannot be encoded, the store fails to persist, or snapshot persistence
    /// fails. Returns [`LifecycleError::AggregateAlreadyExists`] if the stream
    /// already exists.
    // Returns `impl Future + Send` rather than `async fn` so command futures are
    // `Send` in the signature and can be spawned (e.g. from a reactor); see
    // rust-lang/rust#100013. The full error type is irreducibly generic.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)]
    pub fn create<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<
        Output = Result<
            (),
            CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
        >,
    > + Send
    + 'a
    where
        A: Aggregate + HandleCreate<Cmd> + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        async move {
            let key = id.to_key();
            self.create_committed::<A, Cmd>(&key, command, metadata)
                .await
                .map(|_| ())
        }
    }

    /// Shared body of [`create`](Self::create) and
    /// [`create_tracked`](Self::create_tracked). Returns the committed last
    /// position, or `None` when the command produced no events.
    async fn create_committed<A, Cmd>(
        &self,
        id: &S::Id,
        command: &Cmd,
        metadata: &S::Metadata,
    ) -> Result<
        Option<S::Position>,
        CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
    >
    where
        A: Aggregate + HandleCreate<Cmd>,
        A::Event: EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        let new_events = <A as HandleCreate<Cmd>>::handle_create(command)
            .map_err(|error| CommandError::Aggregate(error.into()))?;

        let Some(events) = NonEmpty::from_vec(new_events) else {
            return Ok(None);
        };

        // No preflight existence check: `finalize_create` commits as a new
        // stream and reports `AggregateAlreadyExists` atomically on conflict.
        // The old `stream_version` preflight was a TOCTOU window that let two
        // concurrent creates both succeed under `Unchecked`.
        self.finalize_create::<A>(id, events, metadata)
            .await
            .map(Some)
    }

    /// Execute a command against an existing aggregate stream.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] when the aggregate rejects the command, events
    /// cannot be encoded, the store fails to persist, snapshot persistence
    /// fails, or the aggregate cannot be rebuilt. Optimistic repositories
    /// return [`CommandError::Concurrency`] on conflicts. Returns
    /// [`LifecycleError::AggregateNotFound`] if the stream does not yet exist.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn update<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<
        Output = Result<
            (),
            CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
        >,
    > + Send
    + 'a
    where
        A: Aggregate + Handle<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        async move {
            let key = id.to_key();
            self.update_committed::<A, Cmd>(&key, command, metadata)
                .await
                .map(|_| ())
        }
    }

    /// Shared body of [`update`](Self::update) and
    /// [`update_tracked`](Self::update_tracked). Returns the committed last
    /// position, or `None` when the command produced no events.
    async fn update_committed<A, Cmd>(
        &self,
        id: &S::Id,
        command: &Cmd,
        metadata: &S::Metadata,
    ) -> Result<
        Option<S::Position>,
        CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
    >
    where
        A: Aggregate + Handle<Cmd> + Send,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        let LoadedAggregate {
            aggregate,
            version,
            events_since_snapshot,
        } = self
            .load_aggregate::<A>(id)
            .await
            .map_err(CommandError::Projection)?
            .ok_or(CommandError::Lifecycle(LifecycleError::AggregateNotFound))?;

        let new_events = Handle::<Cmd>::handle(&aggregate, command)
            .map_err(|error| CommandError::Aggregate(error.into()))?;

        let Some(events) = NonEmpty::from_vec(new_events) else {
            return Ok(None);
        };

        self.finalize_update::<A>(
            id,
            aggregate,
            version,
            events_since_snapshot,
            events,
            metadata,
        )
        .await
        .map(Some)
    }

    /// Execute a command that may create or update an aggregate stream.
    ///
    /// If the stream already exists, the command is dispatched via [`Handle`].
    /// If the stream does not yet exist, it is dispatched via [`HandleCreate`].
    ///
    /// Use this method when a command is valid for both new and existing
    /// aggregates and no lifecycle enforcement is required.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] when the aggregate rejects the command, events
    /// cannot be encoded, the store fails to persist, snapshot persistence
    /// fails, or the aggregate cannot be rebuilt. Optimistic repositories
    /// return [`CommandError::Concurrency`] on conflicts.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn upsert<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<
        Output = Result<
            (),
            CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
        >,
    > + Send
    + 'a
    where
        A: Aggregate + Handle<Cmd> + HandleCreate<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        async move {
            let key = id.to_key();
            self.upsert_committed::<A, Cmd>(&key, command, metadata)
                .await
                .map(|_| ())
        }
    }

    /// Shared body of [`upsert`](Self::upsert) and
    /// [`upsert_tracked`](Self::upsert_tracked). Returns the committed last
    /// position, or `None` when the command produced no events.
    async fn upsert_committed<A, Cmd>(
        &self,
        id: &S::Id,
        command: &Cmd,
        metadata: &S::Metadata,
    ) -> Result<
        Option<S::Position>,
        CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
    >
    where
        A: Aggregate + Handle<Cmd> + HandleCreate<Cmd> + Send,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        let loaded = self
            .load_aggregate::<A>(id)
            .await
            .map_err(CommandError::Projection)?;

        if let Some(LoadedAggregate {
            aggregate,
            version,
            events_since_snapshot,
        }) = loaded
        {
            let new_events = Handle::<Cmd>::handle(&aggregate, command)
                .map_err(|error| CommandError::Aggregate(error.into()))?;

            let Some(events) = NonEmpty::from_vec(new_events) else {
                return Ok(None);
            };

            self.finalize_update::<A>(
                id,
                aggregate,
                version,
                events_since_snapshot,
                events,
                metadata,
            )
            .await
            .map(Some)
        } else {
            let new_events = <A as HandleCreate<Cmd>>::handle_create(command)
                .map_err(|error| CommandError::Aggregate(error.into()))?;

            let Some(events) = NonEmpty::from_vec(new_events) else {
                return Ok(None);
            };

            self.finalize_create::<A>(id, events, metadata)
                .await
                .map(Some)
        }
    }
}

impl<S, C, M> Repository<S, C, M>
where
    S: EventStore + GloballyOrderedStore,
    S::Position: Ord,
    C: ConcurrencyStrategy,
{
    /// Load a projection with snapshot support.
    ///
    /// Loads the most recent snapshot (if available), replays events from that
    /// position, and offers a new snapshot after loading.
    ///
    /// The projection snapshot store is supplied explicitly and is independent
    /// of any aggregate snapshot store configured via
    /// [`with_snapshots`](Self::with_snapshots) — mirroring
    /// [`subscribe_with_snapshots`](Self::subscribe_with_snapshots), which also
    /// takes its store as an argument. Because projection snapshots are keyed
    /// by `P::InstanceId` (which differs per projection), passing the store
    /// per call is what lets one repository snapshot several projections of
    /// differing instance-id types. The store is borrowed, so the caller
    /// retains it across calls.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectionError`] when the store fails to load events or when
    /// an event cannot be deserialised.
    #[tracing::instrument(
        skip(self, instance_id, snapshots),
        fields(
            projection_type = std::any::type_name::<P>(),
        )
    )]
    pub async fn load_projection_with_snapshot<P, PS>(
        &self,
        instance_id: &P::InstanceId,
        snapshots: &PS,
    ) -> Result<P, ProjectionError<S::Error>>
    where
        P: Projection<Id = S::Id, Metadata = S::Metadata> + Serialize + DeserializeOwned + Sync,
        P::InstanceId: Send + Sync,
        PS: SnapshotStore<P::InstanceId, Position = S::Position> + Sync,
        M: Sync,
    {
        tracing::debug!("loading projection with snapshot");

        let (mut projection, snapshot_position) =
            crate::subscription::load_snapshot::<P, PS>(snapshots, instance_id).await;

        let filters = P::filters::<S>(instance_id);
        let (event_filters, handlers) = filters.into_event_filters(snapshot_position.as_ref());

        let events = self
            .store
            .load_events(&event_filters)
            .await
            .map_err(ProjectionError::Store)?;

        let event_count = events.len();
        let last_position =
            replay_projection_events(&mut projection, &events, &handlers, &self.store)?;

        if event_count > 0
            && let Some(position) = last_position
        {
            crate::subscription::offer_projection_snapshot::<P, PS>(
                snapshots,
                instance_id,
                event_count as u64,
                &position,
                &projection,
            )
            .await;
        }

        tracing::info!(events_applied = event_count, "projection loaded");
        Ok(projection)
    }
}

impl<S, SS, C> Repository<S, C, Snapshots<SS>>
where
    S: EventStore,
    SS: SnapshotStore<S::Id, Position = S::Position>,
    C: ConcurrencyStrategy,
{
    /// Access the configured snapshot store.
    #[must_use]
    pub const fn snapshot_store(&self) -> &SS {
        &self.snapshots.0
    }
}

impl<S, C, M> Repository<S, C, M>
where
    S: EventStore,
    C: ConcurrencyStrategy,
{
    /// Start a continuous subscription for a projection.
    ///
    /// Returns a [`SubscriptionBuilder`] for starting a stream of projection
    /// updates. The subscription replays historical events first (catch-up
    /// phase), then processes live events as they are committed.
    ///
    /// Subscription snapshots are disabled. Use [`subscribe_with_snapshots()`]
    /// to provide a snapshot store for the subscription.
    ///
    /// [`subscribe_with_snapshots()`]: Self::subscribe_with_snapshots
    ///
    /// # Example
    ///
    /// ```ignore
    /// use tokio_stream::StreamExt;
    ///
    /// let subscription = repo
    ///     .subscribe::<Dashboard>(())
    ///     .start()
    ///     .await?;
    ///
    /// // Current state plus a stream of every subsequent update, taken
    /// // atomically so no update is missed across the boundary.
    /// let (dashboard, mut updates) = subscription.updates();
    /// println!("{dashboard:?}");
    /// while let Some(dashboard) = updates.next().await {
    ///     println!("{dashboard:?}");
    /// }
    /// ```
    pub fn subscribe<P>(
        &self,
        instance_id: P::InstanceId,
    ) -> SubscriptionBuilder<S, P, crate::snapshot::NoSnapshots<S::Checkpoint>>
    where
        S: SubscribableStore + Clone + 'static,
        P: Projection<Id = S::Id, Metadata = S::Metadata>
            + Serialize
            + DeserializeOwned
            + Send
            + Sync
            + 'static,
        P::InstanceId: Clone + Send + Sync + 'static,
        P::Metadata: Send,
    {
        SubscriptionBuilder::new(
            self.store.clone(),
            crate::snapshot::NoSnapshots::new(),
            instance_id,
        )
    }

    /// Start a continuous subscription with an explicit snapshot store.
    ///
    /// The snapshot store is keyed by `P::InstanceId` and tracks the
    /// subscription's checkpoint for faster restart.
    pub fn subscribe_with_snapshots<P, SS>(
        &self,
        instance_id: P::InstanceId,
        snapshots: SS,
    ) -> SubscriptionBuilder<S, P, SS>
    where
        S: SubscribableStore + Clone + 'static,
        P: Projection<Id = S::Id, Metadata = S::Metadata>
            + Serialize
            + DeserializeOwned
            + Send
            + Sync
            + 'static,
        P::InstanceId: Clone + Send + Sync + 'static,
        P::Metadata: Send,
        SS: SnapshotStore<P::InstanceId, Position = S::Checkpoint> + Send + Sync + 'static,
    {
        SubscriptionBuilder::new(self.store.clone(), snapshots, instance_id)
    }

    /// Start a write-side reactor over a checkpointed event stream.
    ///
    /// Checkpoint persistence is disabled by default. Call
    /// [`ReactorBuilder::with_checkpoints`] to resume after restart.
    pub fn react<R>(
        &self,
        reactor: R,
    ) -> ReactorBuilder<S, R, crate::snapshot::NoSnapshots<S::Checkpoint>>
    where
        S: SubscribableStore + Clone + 'static,
        R: Reactor<Id = S::Id, Metadata = S::Metadata>,
    {
        ReactorBuilder::new(
            self.store.clone(),
            reactor,
            crate::snapshot::NoSnapshots::new(),
        )
    }

    /// Execute a command against an existing aggregate stream and return an
    /// exact read-your-writes [`ConsistencyToken`] for the resulting commit.
    ///
    /// This is the one-shot read-your-writes path: it performs the same write
    /// as [`update`](Self::update), then hands back a token naming
    /// *precisely* this commit. Pass it to
    /// [`Subscription::wait_for`](crate::subscription::Subscription::wait_for)
    /// before querying a subscription-fed read model and that model is
    /// guaranteed to reflect the write. Returns `Ok(None)` when the command
    /// produced no events (nothing to wait for).
    ///
    /// Unlike [`consistency_token`](Self::consistency_token), the token is
    /// bound to your write rather than the global commit head, so awaiting
    /// it never blocks on unrelated concurrent writes — and there is no
    /// "call it immediately after" convention to honour. The token is still
    /// [`Serialize`]/[`DeserializeOwned`] for handing to a client to extend
    /// read-your-writes across a process boundary.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] on the same conditions as
    /// [`update`](Self::update), or [`CommandError::Store`] if the commit's
    /// checkpoint cannot be resolved.
    pub async fn update_tracked<A, Cmd>(
        &self,
        id: &A::Id,
        command: &Cmd,
        metadata: &S::Metadata,
    ) -> Result<
        Option<ConsistencyToken<S::Checkpoint>>,
        CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
    >
    where
        S: SubscribableStore,
        A: Aggregate + Handle<Cmd> + Send,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        let key = id.to_key();
        let position = self
            .update_committed::<A, Cmd>(&key, command, metadata)
            .await?;
        self.token_for(position).await.map_err(CommandError::Store)
    }

    /// Execute an upsert command and return an exact read-your-writes
    /// [`ConsistencyToken`] for the resulting commit.
    ///
    /// The token-returning counterpart of [`upsert`](Self::upsert); see
    /// [`update_tracked`](Self::update_tracked) for the read-your-writes
    /// semantics. Returns `Ok(None)` when the command produced no events.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] on the same conditions as
    /// [`upsert`](Self::upsert), or [`CommandError::Store`] if the commit's
    /// checkpoint cannot be resolved.
    pub async fn upsert_tracked<A, Cmd>(
        &self,
        id: &A::Id,
        command: &Cmd,
        metadata: &S::Metadata,
    ) -> Result<
        Option<ConsistencyToken<S::Checkpoint>>,
        CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
    >
    where
        S: SubscribableStore,
        A: Aggregate + Handle<Cmd> + HandleCreate<Cmd> + Send,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        let key = id.to_key();
        let position = self
            .upsert_committed::<A, Cmd>(&key, command, metadata)
            .await?;
        self.token_for(position).await.map_err(CommandError::Store)
    }

    /// Execute a creation command and return an exact read-your-writes
    /// [`ConsistencyToken`] for the resulting commit.
    ///
    /// The token-returning counterpart of [`create`](Self::create); see
    /// [`update_tracked`](Self::update_tracked) for the read-your-writes
    /// semantics. Returns `Ok(None)` when the command produced no events.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] on the same conditions as
    /// [`create`](Self::create), or [`CommandError::Store`] if the commit's
    /// checkpoint cannot be resolved.
    pub async fn create_tracked<A, Cmd>(
        &self,
        id: &A::Id,
        command: &Cmd,
        metadata: &S::Metadata,
    ) -> Result<
        Option<ConsistencyToken<S::Checkpoint>>,
        CommandError<A::Error, C::ConcurrencyError, S::Error, M::SnapshotError>,
    >
    where
        S: SubscribableStore,
        A: Aggregate + HandleCreate<Cmd>,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        C: CommitPolicy<S>,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        let key = id.to_key();
        let position = self
            .create_committed::<A, Cmd>(&key, command, metadata)
            .await?;
        self.token_for(position).await.map_err(CommandError::Store)
    }

    /// Resolve the exact [`ConsistencyToken`] for a just-committed position,
    /// or `None` when no events were committed.
    async fn token_for(
        &self,
        position: Option<S::Position>,
    ) -> Result<Option<ConsistencyToken<S::Checkpoint>>, S::Error>
    where
        S: SubscribableStore,
        M: Sync,
    {
        let Some(position) = position else {
            return Ok(None);
        };
        Ok(self
            .store
            .checkpoint_for_position(&position)
            .await?
            .map(ConsistencyToken::new))
    }

    /// Mint a global read-your-writes [`ConsistencyToken`] capturing the log's
    /// latest committed point, independent of any single write.
    ///
    /// For the common "wait for the write I just made" case, prefer the
    /// one-shot [`update_tracked`](Self::update_tracked) /
    /// [`upsert_tracked`](Self::upsert_tracked) /
    /// [`create_tracked`](Self::create_tracked), which return a token bound to
    /// the commit. Reach for this method when there is no single write to hang
    /// a token on:
    ///
    /// - **Read-freshness / monotonic reads** — capture "as current as *now*"
    ///   without performing a write, then await it before a read so the read
    ///   never regresses.
    /// - **Batching writes** — perform many cheap [`update`](Self::update)s,
    ///   then mint *one* token covering all of them instead of collecting and
    ///   `max()`-ing per-write tokens.
    /// - **Out-of-band writes** — the write happened through a path that did
    ///   not return a token (another service, a migration, a raw retry loop).
    ///
    /// The token is projection-independent: it is a point in the global commit
    /// order, not tied to which events a particular projection consumes. A
    /// subscription resolves it against its *global* progress cursor (advanced
    /// by frontiers across filtered-out events), so `wait_for` returns even
    /// when the captured point does not touch that projection's filter, rather
    /// than stalling. Because it is the global head, awaiting it may block on
    /// unrelated concurrent writes — `update_tracked` avoids that. Returns
    /// `None` only when the store is empty.
    ///
    /// The returned token is [`Serialize`]/[`DeserializeOwned`]: return it to a
    /// client and present it on a later read to extend read-your-writes across
    /// a process boundary.
    ///
    /// # When you do not need this
    ///
    /// [`load_projection`](Self::load_projection) rebuilds from the event
    /// stream and is already consistent with prior writes; tokens are only
    /// for subscription-fed read models. For "is *my entity* updated", that
    /// on-demand path is simpler and immune to global-checkpoint latency.
    ///
    /// # Errors
    ///
    /// Returns the store error if resolving the latest checkpoint fails.
    pub async fn consistency_token(
        &self,
    ) -> Result<Option<ConsistencyToken<S::Checkpoint>>, S::Error>
    where
        S: SubscribableStore,
        M: Sync,
    {
        Ok(self
            .store
            .latest_checkpoint()
            .await?
            .map(ConsistencyToken::new))
    }
}

impl<S, M> Repository<S, Optimistic, M>
where
    S: EventStore,
{
    /// Execute a command against an existing aggregate stream, retrying
    /// automatically on concurrency conflicts.
    ///
    /// Returns the number of attempts made (1-based). Immediately surfaces any
    /// non-concurrency error.
    ///
    /// # Errors
    ///
    /// Returns the last error if all retries are exhausted, or a
    /// non-concurrency error on the first such failure.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn update_with_retry<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
        max_retries: usize,
    ) -> impl Future<
        Output = Result<
            usize,
            CommandError<A::Error, ConcurrencyConflict<S::Position>, S::Error, M::SnapshotError>,
        >,
    > + Send
    + 'a
    where
        A: Aggregate + Handle<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + serde::Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: SnapshotPolicy<S, A> + Sync,
        M::Prepared: Send,
    {
        async move {
            let key = id.to_key();
            let mut attempt = 0;
            loop {
                attempt += 1;
                match self
                    .update_committed::<A, Cmd>(&key, command, metadata)
                    .await
                {
                    Ok(_) => return Ok(attempt),
                    Err(CommandError::Concurrency(_)) if attempt <= max_retries => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, io};

    use super::*;

    #[test]
    fn command_error_display_mentions_aggregate() {
        let error: CommandError<String, Infallible, io::Error, Infallible> =
            CommandError::Aggregate("invalid state".to_string());
        let msg = error.to_string();
        assert!(msg.contains("aggregate rejected command"));
        assert!(error.source().is_none());
    }

    #[test]
    fn command_error_store_has_source() {
        let error: CommandError<String, Infallible, io::Error, Infallible> =
            CommandError::Store(io::Error::other("store error"));
        assert!(error.source().is_some());
    }

    #[test]
    fn optimistic_command_error_concurrency_mentions_conflict() {
        let conflict = ConcurrencyConflict {
            expected: Some(1u64),
            actual: Some(2u64),
        };
        let error: CommandError<String, ConcurrencyConflict<u64>, io::Error, Infallible> =
            CommandError::Concurrency(conflict);
        let msg = error.to_string();
        assert!(msg.contains("concurrency conflict"));
        assert!(error.source().is_none());
    }

    #[test]
    fn lifecycle_error_aggregate_not_found_displays() {
        let err = LifecycleError::AggregateNotFound;
        assert_eq!(err.to_string(), "aggregate not found");
    }

    #[test]
    fn lifecycle_error_aggregate_already_exists_displays() {
        let err = LifecycleError::AggregateAlreadyExists;
        assert_eq!(err.to_string(), "aggregate already exists");
    }

    #[test]
    fn command_error_lifecycle_propagates_inner_message() {
        // #[error(transparent)] means the outer message equals the inner one.
        let inner = LifecycleError::AggregateNotFound;
        let error: CommandError<String, Infallible, io::Error, Infallible> =
            CommandError::Lifecycle(inner);
        assert_eq!(error.to_string(), inner.to_string());
    }

    #[test]
    fn command_error_projection_has_source() {
        let error: CommandError<String, Infallible, io::Error, Infallible> =
            CommandError::Projection(crate::projection::ProjectionError::Store(io::Error::other(
                "store error",
            )));
        assert!(error.to_string().contains("rebuild aggregate"));
        assert!(error.source().is_some());
    }
}
