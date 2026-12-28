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

use nonempty::NonEmpty;
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::{
    aggregate::{Aggregate, Handle, HandleCreate},
    concurrency::ConcurrencyConflict,
    event::{EventKind, ProjectionEvent},
    key::StorageKey,
    projection::{EventHandler, Projection, ProjectionError, Routes},
    reactor::{Reactor, ReactorBuilder},
    snapshot::{NoSnapshots, Snapshot, SnapshotPolicy, SnapshotStore},
    store::{EventFilter, EventStore, OptimisticCommitError, StoredEvent, StoredEvents},
    subscription::{CheckpointedEvents, ConsistencyToken, SubscribableStore, SubscriptionBuilder},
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

/// Error type for command execution.
#[derive(Debug, Error)]
pub enum CommandError<AggregateError, Position, StoreError>
where
    Position: std::fmt::Debug + 'static,
    StoreError: std::error::Error + 'static,
{
    #[error("aggregate rejected command: {0}")]
    Aggregate(AggregateError),
    #[error(transparent)]
    Lifecycle(LifecycleError),
    /// Another writer appended to the stream after it was loaded.
    #[error(transparent)]
    Concurrency(ConcurrencyConflict<Position>),
    #[error("failed to rebuild aggregate state: {0}")]
    Projection(#[source] ProjectionError<StoreError>),
    #[error("failed to persist events: {0}")]
    Store(#[source] StoreError),
}

/// Whether a repository snapshots aggregates: [`NoSnapshots`] or [`Snapshots`].
///
/// This is a separate trait from [`SnapshotStore`] so that aggregates need
/// serde support only when snapshots are enabled.
#[doc(hidden)]
pub trait AggregateSnapshots<S: EventStore, A: Aggregate>: private::Sealed {
    /// Whether to save, given the number of events since the last snapshot.
    fn should_snapshot(&self, events_since: u64) -> bool;

    /// Load the latest snapshot. Failures are logged; the caller replays the
    /// full stream instead.
    fn load(&self, id: &S::Id) -> impl Future<Output = Option<Snapshot<S::Position, A>>> + Send;

    /// Save a snapshot.
    ///
    /// Infallible by design: the events are already committed, so reporting a
    /// failure would invite the caller to retry a command that succeeded.
    /// Failures are logged; the next load replays more events.
    fn save(
        &self,
        id: &S::Id,
        snapshot: Snapshot<S::Position, A>,
    ) -> impl Future<Output = ()> + Send;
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
fn replay_projection_events<'a, P, S>(
    projection: &mut P,
    events: impl IntoIterator<Item = &'a StoredEvent<S::Id, S::Position, S::Data, S::Metadata>>,
    routes: &Routes<S, EventHandler<P, S>>,
    store: &S,
) -> Result<(), ProjectionError<S::Error>>
where
    S: EventStore + 'a,
    P: Projection<Id = S::Id, Metadata = S::Metadata>,
{
    for stored in events {
        for handler in routes.handlers_for(stored) {
            (handler)(projection, stored, store)
                .map_err(|error| ProjectionError::EventDecode(error.into_decode_error()))?;
        }
    }

    Ok(())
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
///     .with_snapshots(snapshot_store, SnapshotPolicy::Every(100));
/// ```
#[derive(Clone)]
pub struct Snapshots<SS> {
    pub(crate) store: SS,
    pub(crate) policy: SnapshotPolicy,
}

impl<Pos> Snapshots<NoSnapshots<Pos>> {
    /// Neither load nor save anything.
    pub(crate) const fn disabled() -> Self {
        Self::new(NoSnapshots::new(), SnapshotPolicy::Never)
    }
}

impl<SS> Snapshots<SS> {
    pub(crate) const fn new(store: SS, policy: SnapshotPolicy) -> Self {
        Self { store, policy }
    }

    /// Save a snapshot if the policy says it is due, resetting `events_since`
    /// once it is saved.
    pub(crate) async fn save_if_due<Id, T>(
        &self,
        kind: &str,
        id: &Id,
        events_since: &mut u64,
        snapshot: Snapshot<SS::Position, T>,
    ) -> Result<(), SS::Error>
    where
        Id: Sync,
        T: Serialize + Send,
        SS: SnapshotStore<Id>,
    {
        if self.policy.is_due(*events_since) {
            self.store.save(kind, id, snapshot).await?;
            *events_since = 0;
        }
        Ok(())
    }
}

mod private {
    /// Sealed marker used to constrain type-state policies.
    pub trait Sealed {}

    impl<Pos> Sealed for super::NoSnapshots<Pos> {}
    impl<SS> Sealed for super::Snapshots<SS> {}
}

impl<S, A> AggregateSnapshots<S, A> for NoSnapshots<S::Position>
where
    S: EventStore,
    A: Aggregate + Send,
{
    fn should_snapshot(&self, _events_since: u64) -> bool {
        false
    }

    fn load(&self, _id: &S::Id) -> impl Future<Output = Option<Snapshot<S::Position, A>>> + Send {
        std::future::ready(None)
    }

    fn save(
        &self,
        _id: &S::Id,
        _snapshot: Snapshot<S::Position, A>,
    ) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

impl<S, A, SS> AggregateSnapshots<S, A> for Snapshots<SS>
where
    S: EventStore,
    A: Aggregate + Serialize + DeserializeOwned + Send,
    SS: SnapshotStore<S::Id, Position = S::Position>,
{
    fn should_snapshot(&self, events_since: u64) -> bool {
        self.policy.is_due(events_since)
    }

    async fn load(&self, id: &S::Id) -> Option<Snapshot<S::Position, A>> {
        self.store
            .load(A::KIND, id)
            .await
            .inspect_err(|error| {
                tracing::error!(%error, "failed to load snapshot, falling back to full replay");
            })
            .ok()
            .flatten()
    }

    async fn save(&self, id: &S::Id, snapshot: Snapshot<S::Position, A>) {
        if let Err(error) = self.store.save(A::KIND, id, snapshot).await {
            tracing::warn!(%error, "failed to store aggregate snapshot");
        }
    }
}

/// A [`Repository`] with aggregate snapshots, as returned by
/// [`Repository::with_snapshots`].
///
/// ```ignore
/// let repo: SnapshotRepository<_, _> = Repository::new(store)
///     .with_snapshots(snapshot::inmemory::Store::new(), SnapshotPolicy::Every(100));
/// ```
pub type SnapshotRepository<S, SS> = Repository<S, Snapshots<SS>>;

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
/// let repo_with_snaps = repo.with_snapshots(snapshot_store, SnapshotPolicy::Every(100));
/// ```
///
/// # Concurrency
///
/// Every write checks that the stream has not changed since it was loaded, and
/// fails with [`CommandError::Concurrency`] if it has. Use
/// [`update_with_retry()`](Self::update_with_retry) to retry on conflicts.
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
pub struct Repository<S, M = NoSnapshots<<S as EventStore>::Position>>
where
    S: EventStore,
{
    pub(crate) store: S,
    snapshots: M,
}

impl<S> Repository<S>
where
    S: EventStore,
{
    /// Construct a repository without snapshots.
    #[must_use]
    pub const fn new(store: S) -> Self {
        Self {
            store,
            snapshots: NoSnapshots::new(),
        }
    }
}

// A `Repository` only holds handles to its stores, so a clone is another view
// of the same backends. This lets a reactor capture a configured repository to
// issue commands.
impl<S, M> Clone for Repository<S, M>
where
    S: EventStore + Clone,
    M: Clone,
{
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            snapshots: self.snapshots.clone(),
        }
    }
}

impl<S, M> Repository<S, M>
where
    S: EventStore,
{
    /// Access the underlying event store.
    #[must_use]
    pub const fn event_store(&self) -> &S {
        &self.store
    }

    /// Enable aggregate snapshots, saved to `store` when `policy` says so.
    #[must_use]
    pub fn with_snapshots<SS>(
        self,
        store: SS,
        policy: SnapshotPolicy,
    ) -> Repository<S, Snapshots<SS>>
    where
        SS: SnapshotStore<S::Id, Position = S::Position>,
    {
        Repository {
            store: self.store,
            snapshots: Snapshots::new(store, policy),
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

        let routes = P::filters::<S>(instance_id).routes;
        let event_filters = routes.event_filters();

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

        replay_projection_events(&mut projection, &events, &routes, &self.store)?;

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
        M: AggregateSnapshots<S, A> + Sync,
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
        M: AggregateSnapshots<S, A> + Sync,
    {
        let snapshot = self.snapshots.load(id).await;

        let filters = aggregate_event_filters::<S, A::Event>(
            A::KIND,
            id,
            snapshot.as_ref().map(|snapshot| &snapshot.position),
        );

        let events = self
            .store
            .load_events(&filters)
            .await
            .map_err(ProjectionError::Store)?;

        if let Some(Snapshot {
            data: mut agg,
            position,
        }) = snapshot
        {
            // Resume from snapshot; apply subsequent events.
            let last_event_pos = apply_stored_events::<A, S>(&mut agg, &self.store, &events)
                .map_err(ProjectionError::EventDecode)?;
            let version = last_event_pos.or(Some(position));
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

    /// Commit the events produced by a command and, if one is due, save a
    /// snapshot.
    ///
    /// `loaded` is the aggregate that handled the command, or `None` for a new
    /// stream.
    async fn commit<A>(
        &self,
        id: &S::Id,
        loaded: Option<LoadedAggregate<A, S::Position>>,
        events: NonEmpty<A::Event>,
        metadata: &S::Metadata,
    ) -> Result<S::Position, CommandError<A::Error, S::Position, S::Error>>
    where
        A: Aggregate + Send,
        A::Event: EventKind + Serialize + Send + Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let is_new = loaded.is_none();
        let (aggregate, version, events_since_snapshot) = match loaded {
            Some(loaded) => (
                Some(loaded.aggregate),
                loaded.version,
                loaded.events_since_snapshot,
            ),
            None => (None, None, 0),
        };

        // Built before the commit, which consumes the events, and only if it
        // will be saved.
        let snapshot = self
            .snapshots
            .should_snapshot(events_since_snapshot + events.len() as u64)
            .then(|| {
                aggregate.map_or_else(
                    || create_from_new_events::<A>(&events),
                    |mut aggregate| {
                        for event in &events {
                            aggregate.apply(event);
                        }
                        aggregate
                    },
                )
            });

        let position = self
            .store
            .commit_events_optimistic::<A::Event>(A::KIND, id, version, events, metadata)
            .await
            .map_err(|error| match error {
                // The commit expected a new stream, so a conflict means it
                // exists.
                OptimisticCommitError::Conflict(_) if is_new => {
                    CommandError::Lifecycle(LifecycleError::AggregateAlreadyExists)
                }
                OptimisticCommitError::Conflict(conflict) => CommandError::Concurrency(conflict),
                OptimisticCommitError::Store(err)
                | OptimisticCommitError::Serialization { source: err, .. } => {
                    CommandError::Store(err)
                }
            })?
            .last_position;

        if let Some(data) = snapshot {
            let position = position.clone();
            self.snapshots.save(id, Snapshot { position, data }).await;
        }

        Ok(position)
    }

    /// Execute a creation command, initialising a new aggregate stream.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] when the aggregate rejects the command, events
    /// cannot be encoded, or the store fails to persist. Returns
    /// [`LifecycleError::AggregateAlreadyExists`] if the stream already exists.
    // Returns `impl Future + Send` rather than `async fn` so command futures are
    // `Send` in the signature and can be spawned (e.g. from a reactor); see
    // rust-lang/rust#100013. The full error type is irreducibly generic.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)]
    pub fn create<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<Output = Result<(), CommandError<A::Error, S::Position, S::Error>>> + Send + 'a
    where
        A: Aggregate + HandleCreate<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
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
    ) -> Result<Option<S::Position>, CommandError<A::Error, S::Position, S::Error>>
    where
        A: Aggregate + HandleCreate<Cmd> + Send,
        A::Event: EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let new_events = <A as HandleCreate<Cmd>>::handle_create(command)
            .map_err(|error| CommandError::Aggregate(error.into()))?;

        let Some(events) = NonEmpty::from_vec(new_events) else {
            return Ok(None);
        };

        // No preflight existence check: `commit` commits as a new
        // stream and reports `AggregateAlreadyExists` atomically on conflict.
        self.commit::<A>(id, None, events, metadata).await.map(Some)
    }

    /// Execute a command against an existing aggregate stream.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] when the aggregate rejects the command, events
    /// cannot be encoded, the store fails to persist, snapshot persistence
    /// fails, or the aggregate cannot be rebuilt. Returns
    /// [`CommandError::Concurrency`] on conflicts. Returns
    /// [`LifecycleError::AggregateNotFound`] if the stream does not yet exist.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn update<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<Output = Result<(), CommandError<A::Error, S::Position, S::Error>>> + Send + 'a
    where
        A: Aggregate + Handle<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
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
    ) -> Result<Option<S::Position>, CommandError<A::Error, S::Position, S::Error>>
    where
        A: Aggregate + Handle<Cmd> + Send,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let loaded = self
            .load_aggregate::<A>(id)
            .await
            .map_err(CommandError::Projection)?
            .ok_or(CommandError::Lifecycle(LifecycleError::AggregateNotFound))?;

        let new_events = Handle::<Cmd>::handle(&loaded.aggregate, command)
            .map_err(|error| CommandError::Aggregate(error.into()))?;

        let Some(events) = NonEmpty::from_vec(new_events) else {
            return Ok(None);
        };

        self.commit::<A>(id, Some(loaded), events, metadata)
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
    /// fails, or the aggregate cannot be rebuilt. Returns
    /// [`CommandError::Concurrency`] on conflicts.
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn upsert<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<Output = Result<(), CommandError<A::Error, S::Position, S::Error>>> + Send + 'a
    where
        A: Aggregate + Handle<Cmd> + HandleCreate<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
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
    ) -> Result<Option<S::Position>, CommandError<A::Error, S::Position, S::Error>>
    where
        A: Aggregate + Handle<Cmd> + HandleCreate<Cmd> + Send,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let loaded = self
            .load_aggregate::<A>(id)
            .await
            .map_err(CommandError::Projection)?;

        if let Some(loaded) = loaded {
            let new_events = Handle::<Cmd>::handle(&loaded.aggregate, command)
                .map_err(|error| CommandError::Aggregate(error.into()))?;

            let Some(events) = NonEmpty::from_vec(new_events) else {
                return Ok(None);
            };

            self.commit::<A>(id, Some(loaded), events, metadata)
                .await
                .map(Some)
        } else {
            let new_events = <A as HandleCreate<Cmd>>::handle_create(command)
                .map_err(|error| CommandError::Aggregate(error.into()))?;

            let Some(events) = NonEmpty::from_vec(new_events) else {
                return Ok(None);
            };

            self.commit::<A>(id, None, events, metadata).await.map(Some)
        }
    }
}

impl<S, M> Repository<S, M>
where
    S: SubscribableStore,
{
    /// Load a projection with snapshot support.
    ///
    /// Loads the most recent snapshot (if available), replays the events after
    /// it, and saves a new snapshot if `policy` says so.
    ///
    /// The returned projection reflects every committed event. The snapshot
    /// covers only [settled](CheckpointedEvents::settled) events, so an event
    /// from a transaction still in flight is picked up by a later load rather
    /// than skipped. Snapshots are therefore keyed by
    /// [`Checkpoint`](SubscribableStore::Checkpoint), not by position, and
    /// events are applied in checkpoint order, as in a subscription.
    ///
    /// The projection snapshot store is supplied explicitly and is independent
    /// of any aggregate snapshot store configured via
    /// [`with_snapshots`](Self::with_snapshots) — mirroring
    /// [`SubscriptionBuilder::with_snapshots`], which also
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
        policy: SnapshotPolicy,
    ) -> Result<P, ProjectionError<S::Error>>
    where
        P: Projection<Id = S::Id, Metadata = S::Metadata> + Serialize + DeserializeOwned + Sync,
        P::InstanceId: Send + Sync,
        PS: SnapshotStore<P::InstanceId, Position = S::Checkpoint> + Sync,
        M: Sync,
    {
        tracing::debug!("loading projection with snapshot");

        let (mut projection, checkpoint) =
            crate::subscription::load_snapshot::<P, PS>(snapshots, instance_id).await;

        let routes = P::filters::<S>(instance_id).routes;
        let event_filters = routes.event_filters();

        let CheckpointedEvents { settled, unsettled } = self
            .store
            .load_checkpointed(&event_filters, checkpoint.as_ref())
            .await
            .map_err(ProjectionError::Store)?;

        let events = settled.iter().map(|delivery| &delivery.event);
        replay_projection_events(&mut projection, events, &routes, &self.store)?;
        if let Some(last) = settled.last()
            && policy.is_due(settled.len() as u64)
        {
            let snapshot = Snapshot {
                position: last.checkpoint.clone(),
                data: &projection,
            };
            if let Err(error) = snapshots.save(P::KIND, instance_id, snapshot).await {
                tracing::warn!(%error, "failed to store projection snapshot");
            }
        }
        replay_projection_events(&mut projection, &unsettled, &routes, &self.store)?;

        let event_count = settled.len() + unsettled.len();
        tracing::info!(events_applied = event_count, "projection loaded");
        Ok(projection)
    }
}

impl<S, SS> Repository<S, Snapshots<SS>>
where
    S: EventStore,
    SS: SnapshotStore<S::Id, Position = S::Position>,
{
    /// Access the configured snapshot store.
    #[must_use]
    pub const fn snapshot_store(&self) -> &SS {
        &self.snapshots.store
    }
}

impl<S, M> Repository<S, M>
where
    S: EventStore,
{
    /// Start a continuous subscription for a projection.
    ///
    /// Returns a [`SubscriptionBuilder`] for starting a stream of projection
    /// updates. The subscription replays historical events first (catch-up
    /// phase), then processes live events as they are committed.
    ///
    /// Subscription snapshots are disabled. Use [`with_snapshots()`]
    /// to provide a snapshot store for the subscription.
    ///
    /// [`with_snapshots()`]: SubscriptionBuilder::with_snapshots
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
    ) -> SubscriptionBuilder<S, P, NoSnapshots<S::Checkpoint>>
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
        SubscriptionBuilder::new(self.store.clone(), Snapshots::disabled(), instance_id)
    }

    /// Start a write-side reactor over a checkpointed event stream.
    ///
    /// Checkpoint persistence is disabled by default. Call
    /// [`ReactorBuilder::with_checkpoints`] to resume after restart.
    pub fn react<R>(&self, reactor: R) -> ReactorBuilder<S, R, NoSnapshots<S::Checkpoint>>
    where
        S: SubscribableStore + Clone + 'static,
        R: Reactor<Id = S::Id, Metadata = S::Metadata>,
    {
        ReactorBuilder::new(self.store.clone(), reactor, Snapshots::disabled())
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
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn update_tracked<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<
        Output = Result<
            Option<ConsistencyToken<S::Checkpoint>>,
            CommandError<A::Error, S::Position, S::Error>,
        >,
    > + Send
    + 'a
    where
        S: SubscribableStore,
        A: Aggregate + Handle<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        async move {
            let key = id.to_key();
            let position = self
                .update_committed::<A, Cmd>(&key, command, metadata)
                .await?;
            self.token_for(position).await.map_err(CommandError::Store)
        }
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
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn upsert_tracked<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<
        Output = Result<
            Option<ConsistencyToken<S::Checkpoint>>,
            CommandError<A::Error, S::Position, S::Error>,
        >,
    > + Send
    + 'a
    where
        S: SubscribableStore,
        A: Aggregate + Handle<Cmd> + HandleCreate<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        async move {
            let key = id.to_key();
            let position = self
                .upsert_committed::<A, Cmd>(&key, command, metadata)
                .await?;
            self.token_for(position).await.map_err(CommandError::Store)
        }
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
    #[allow(clippy::manual_async_fn, clippy::type_complexity)] // see `create`
    pub fn create_tracked<'a, A, Cmd>(
        &'a self,
        id: &'a A::Id,
        command: &'a Cmd,
        metadata: &'a S::Metadata,
    ) -> impl Future<
        Output = Result<
            Option<ConsistencyToken<S::Checkpoint>>,
            CommandError<A::Error, S::Position, S::Error>,
        >,
    > + Send
    + 'a
    where
        S: SubscribableStore,
        A: Aggregate + HandleCreate<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: EventKind + Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        async move {
            let key = id.to_key();
            let position = self
                .create_committed::<A, Cmd>(&key, command, metadata)
                .await?;
            self.token_for(position).await.map_err(CommandError::Store)
        }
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

impl<S, M> Repository<S, M>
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
    ) -> impl Future<Output = Result<usize, CommandError<A::Error, S::Position, S::Error>>> + Send + 'a
    where
        A: Aggregate + Handle<Cmd> + Send + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: ProjectionEvent + EventKind + serde::Serialize + Send + Sync,
        Cmd: Sync,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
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
        let error: CommandError<String, u64, io::Error> =
            CommandError::Aggregate("invalid state".to_string());
        let msg = error.to_string();
        assert!(msg.contains("aggregate rejected command"));
        assert!(error.source().is_none());
    }

    #[test]
    fn command_error_store_has_source() {
        let error: CommandError<String, u64, io::Error> =
            CommandError::Store(io::Error::other("store error"));
        assert!(error.source().is_some());
    }

    #[test]
    fn optimistic_command_error_concurrency_mentions_conflict() {
        let conflict = ConcurrencyConflict {
            expected: Some(1u64),
            actual: Some(2u64),
        };
        let error: CommandError<String, u64, io::Error> = CommandError::Concurrency(conflict);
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
        let error: CommandError<String, u64, io::Error> = CommandError::Lifecycle(inner);
        assert_eq!(error.to_string(), inner.to_string());
    }

    #[test]
    fn command_error_projection_has_source() {
        let error: CommandError<String, u64, io::Error> = CommandError::Projection(
            crate::projection::ProjectionError::Store(io::Error::other("store error")),
        );
        assert!(error.to_string().contains("rebuild aggregate"));
        assert!(error.source().is_some());
    }
}
