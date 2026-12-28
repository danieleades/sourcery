//! Push-based projection subscriptions.
//!
//! This module provides continuous event subscriptions that keep projections
//! up-to-date as events are committed. Unlike [`Repository::load_projection`],
//! which rebuilds a projection from scratch on each call, subscriptions
//! maintain an in-memory projection that updates in real time.
//!
//! # Overview
//!
//! A subscription:
//! 1. Replays historical events (catch-up phase)
//! 2. Transitions to processing live events as they are committed
//! 3. Maintains the live projection, readable via
//!    [`current`](Subscription::current), with each subsequent update available
//!    through the opt-in stream from [`updates`](Subscription::updates)
//!
//! # Example
//!
//! ```ignore
//! let subscription = repository
//!     .subscribe::<Dashboard>(())
//!     .start()
//!     .await?;
//!
//! // Read your own write: await the write's token, then read the live model.
//! let token = repository
//!     .update::<Account>(&id, &deposit, &metadata).tracked()
//!     .execute()
//!     .await?;
//! let dashboard = subscription.read_after(token).await?;
//! println!("{dashboard:?}");
//!
//! // Later, shut down gracefully
//! subscription.stop().await?;
//! ```
//!
//! [`Repository::load_projection`]: crate::repository::Repository::load_projection

use std::{future::Future, marker::PhantomData, pin::Pin};

use futures_core::Stream;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{sync::watch, task::JoinHandle};
use tokio_stream::{StreamExt, wrappers::WatchStream};

use crate::{
    event,
    projection::{EventHandler, Projection, Routes},
    repository::{Snapshots, private},
    snapshot,
    snapshot::{NoSnapshots, Snapshot, SnapshotStore},
    store::{EventFilter, EventStore, StoredEvent},
};

/// An event as stored by `S`.
type EventOf<S> = StoredEvent<
    <S as EventStore>::Id,
    <S as EventStore>::Position,
    <S as EventStore>::Data,
    <S as EventStore>::Metadata,
>;

/// A stored event paired with the [`Checkpoint`](EventStore::Checkpoint)
/// that marks its place in the commit-ordered delivery stream.
///
/// The `event` is the ordinary [`StoredEvent`]; the `checkpoint` is the opaque,
/// ordered cursor a subscriber persists to resume later.
pub struct Checkpointed<S: SubscribableStore + ?Sized> {
    /// Cursor marking this event's position in the delivery stream.
    pub checkpoint: S::Checkpoint,
    /// The delivered event.
    pub event: EventOf<S>,
}

/// Matching events loaded by [`SubscribableStore::load_checkpointed`].
pub struct CheckpointedEvents<S: SubscribableStore + ?Sized> {
    /// Events that are safe to resume after: no matching event can later appear
    /// at or before their checkpoints. In checkpoint order.
    pub settled: Vec<Checkpointed<S>>,
    /// Later events, also committed and in order. A concurrent writer may still
    /// commit an event that sorts before them, so they have no checkpoint to
    /// resume from.
    pub unsettled: Vec<EventOf<S>>,
}

/// An item yielded by [`SubscribableStore::subscribe`]: either a matching event
/// or a global progress frontier.
///
/// Server-side filtering means non-matching events never reach the subscriber,
/// so their checkpoints cannot be observed from the event stream. [`Frontier`]
/// closes that gap: it reports the highest *stable* global checkpoint through
/// which the store guarantees no (further) matching event exists, letting a
/// subscriber advance a global progress cursor across filtered-out events. This
/// is what makes [`Subscription::wait_for`] resolve a global
/// [`ConsistencyToken`] instead of stalling when a write does not touch the
/// projection's filter.
///
/// A `Frontier` carries no event and must not apply a handler, emit an update,
/// or trigger a snapshot — it only advances global progress.
///
/// [`Frontier`]: Delivery::Frontier
pub enum Delivery<S: SubscribableStore + ?Sized> {
    /// A filter-matching event at its delivery checkpoint.
    Event(Checkpointed<S>),
    /// No (further) matching event exists through this stable global
    /// checkpoint; advance global progress to here.
    Frontier(S::Checkpoint),
}

/// An opaque, ordered marker for a point in a store's commit-ordered delivery
/// stream, used to bridge CQRS eventual consistency into read-your-writes.
///
/// A token is produced *after a write* by
/// [`Repository::consistency_token`](crate::repository::Repository::consistency_token)
/// and consumed by [`Subscription::wait_for`], which blocks until a read-side
/// subscription has processed at least up to that point. Awaiting a token
/// before querying a subscription-fed read model guarantees the model reflects
/// the write — turning an eventually-consistent projection into a monotonic,
/// read-your-writes one on demand.
///
/// The token wraps a store's [`Checkpoint`](EventStore::Checkpoint), so
/// it inherits the checkpoint's total order. To await several writes at once,
/// keep the largest (`tokens.into_iter().max()`). It is [`Serialize`]/
/// [`DeserializeOwned`] so it can be returned to a client and presented on a
/// later read, extending the guarantee across a process boundary.
///
/// # On-demand projections do not need this
///
/// [`Repository::load_projection`](crate::repository::Repository::load_projection)
/// rebuilds from the event stream on each call and is already strongly
/// consistent with prior writes. Tokens exist for *subscription-fed* read
/// models
/// (see [`Repository::subscribe`](crate::repository::Repository::subscribe)),
/// which are the only place the eventual-consistency window is observable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConsistencyToken<C>(C);

impl<C> ConsistencyToken<C> {
    /// Wrap a checkpoint as a consistency token.
    pub const fn new(checkpoint: C) -> Self {
        Self(checkpoint)
    }

    /// Borrow the underlying checkpoint.
    pub const fn checkpoint(&self) -> &C {
        &self.0
    }

    /// Unwrap into the underlying checkpoint.
    pub fn into_checkpoint(self) -> C {
        self.0
    }
}

/// Error returned by [`Subscription::wait_for`] when the requested checkpoint
/// cannot be awaited.
#[derive(Debug, thiserror::Error)]
pub enum WaitError {
    /// The subscription stopped (gracefully or due to a failure) before
    /// processing up to the requested checkpoint.
    ///
    /// To recover the underlying failure, call
    /// [`Subscription::stop`](Subscription::stop) and inspect its error.
    #[error("subscription stopped before reaching the requested checkpoint")]
    SubscriptionStopped,
}

/// A store that supports push-based event subscriptions.
///
/// Extends [`EventStore`] with a `subscribe` method that returns a stream of
/// events. The stream replays historical events first, then yields live events
/// as they are committed.
///
/// This is a separate trait (not on [`EventStore`] directly) because not all
/// stores support push notifications. The in-memory store uses
/// `tokio::sync::broadcast`; a `PostgreSQL` implementation uses `LISTEN/NOTIFY`
/// plus transaction-id stability gating.
///
/// Subscription delivery order comes from [`Checkpoint`](EventStore::Checkpoint), not
/// from [`EventStore::Position`], so a store with per-stream (or `()`)
/// positions can still be subscribable.
///
/// # Checkpoints versus positions
///
/// A subscription cursor is **not** an [`EventStore::Position`]. `Position` is
/// the per-stream version assigned at write time; it is dense per stream but
/// not a safe global subscription cursor on stores where positions become
/// visible out of assignment order (e.g. `BIGSERIAL` under concurrent commits).
/// [`Checkpoint`](EventStore::Checkpoint) is a store-defined, opaque, ordered cursor
/// that advances in *delivery* order and is gap-free for resumption.
// ANCHOR: subscribable_store_trait
pub trait SubscribableStore: EventStore {
    /// Subscribe to events matching the given filters.
    ///
    /// Returns a stream that:
    /// 1. Yields all historical events after `from` (catch-up phase)
    /// 2. Yields live events as they are committed (live phase)
    ///
    /// `from` is **exclusive**: the stream yields events strictly *after* the
    /// given checkpoint. Pass `None` to start from the beginning.
    ///
    /// **Delivery guarantee**: matching events ([`Delivery::Event`]) are
    /// delivered at-least-once in strictly increasing
    /// [`Checkpoint`](EventStore::Checkpoint) order. The stream may yield duplicate
    /// events during the catch-up-to-live transition; the subscription loop
    /// deduplicates by checkpoint.
    ///
    /// **Frontier guarantee**: whenever the stream has delivered every matching
    /// event through some stable global checkpoint `F` and is about to idle, it
    /// yields [`Delivery::Frontier(F)`](Delivery::Frontier). `F` must be chosen
    /// so that no matching event with checkpoint `<= F` can ever be delivered
    /// afterwards (i.e. `F` is below the store's stability boundary). This lets
    /// subscribers advance a *global* progress cursor across filtered-out
    /// events, which [`Subscription::wait_for`] relies on. Stores that
    /// cannot cheaply compute a frontier may omit it, at the cost of
    /// `wait_for` stalling for tokens beyond the projection's own events.
    fn subscribe(
        &self,
        filters: &[EventFilter<Self::Id, Self::Position>],
        from: Option<Self::Checkpoint>,
    ) -> Pin<Box<impl Stream<Item = Result<Delivery<Self>, Self::Error>> + Send + '_>>;

    /// Load every committed event matching `filters` strictly after `from`.
    ///
    /// Unlike [`subscribe`](Self::subscribe), this includes events that are not
    /// yet settled, so the result reflects all prior writes. Persist a resume
    /// cursor only from the [`settled`](CheckpointedEvents::settled) events.
    ///
    /// # Errors
    ///
    /// Returns a store-specific error when loading fails.
    fn load_checkpointed(
        &self,
        filters: &[EventFilter<Self::Id, Self::Position>],
        from: Option<&Self::Checkpoint>,
    ) -> impl Future<Output = Result<CheckpointedEvents<Self>, Self::Error>> + Send;

    /// The largest checkpoint currently reachable by catch-up for `filters`.
    ///
    /// Used to decide when a freshly started subscription has finished
    /// replaying history. Returns `None` when no matching events exist.
    ///
    /// # Errors
    ///
    /// Returns a store-specific error when the query fails.
    fn current_checkpoint(
        &self,
        filters: &[EventFilter<Self::Id, Self::Position>],
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send;

    /// The latest committed [`Checkpoint`](EventStore::Checkpoint) across *all*
    /// events, ignoring filters; `None` when the store is empty.
    ///
    /// This mints a global, projection-independent read-your-writes token: call
    /// it after a write to capture "the log now includes my commit", then await
    /// the token on any subscription via [`Subscription::wait_for`]. Unlike
    /// [`current_checkpoint`](Self::current_checkpoint), it is unfiltered, so
    /// the token is meaningful regardless of which projection later
    /// consumes it.
    ///
    /// The returned checkpoint must be one a subscriber's global progress
    /// cursor can eventually reach — i.e. the caller's just-committed
    /// events are included and become stable. It need not itself be below
    /// the stability boundary at call time; it only has to become so.
    ///
    /// # Errors
    ///
    /// Returns a store-specific error when the query fails.
    fn latest_checkpoint(
        &self,
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send;
}
// ANCHOR_END: subscribable_store_trait

/// Errors that can occur in the shared subscription/reactor runner lifecycle.
#[derive(Debug, thiserror::Error)]
pub enum Error<StoreError>
where
    StoreError: std::error::Error + 'static,
{
    /// The event store returned an error.
    #[error("store error: {0}")]
    Store(#[source] StoreError),
    /// An event could not be decoded.
    #[error("failed to decode event: {0}")]
    EventDecode(#[source] event::DecodeError<StoreError>),
    /// The subscription ended before completing catch-up.
    #[error("subscription ended before catch-up completed")]
    CatchupInterrupted,
    /// The subscription task panicked.
    #[error("subscription task panicked")]
    TaskPanicked,
}

/// Handle to a running subscription.
///
/// Dropping the handle sends a best-effort stop signal. Call [`stop()`] for
/// graceful shutdown and to observe task errors.
///
/// [`stop()`]: SubscriptionHandle::stop
pub(crate) struct SubscriptionHandle<StoreError, TaskError = Error<StoreError>>
where
    StoreError: std::error::Error + 'static,
    TaskError: From<Error<StoreError>>,
{
    stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), TaskError>>>,
    store_error: PhantomData<fn() -> StoreError>,
}

impl<StoreError, TaskError> SubscriptionHandle<StoreError, TaskError>
where
    StoreError: std::error::Error + 'static,
    TaskError: From<Error<StoreError>>,
{
    pub(crate) fn new(
        stop_tx: tokio::sync::oneshot::Sender<()>,
        task: JoinHandle<Result<(), TaskError>>,
    ) -> Self {
        Self {
            stop_tx: Some(stop_tx),
            task: Some(task),
            store_error: PhantomData,
        }
    }

    /// Stop the subscription gracefully and wait for it to finish.
    ///
    /// # Errors
    ///
    /// Returns the subscription's error if it failed before being stopped.
    #[allow(clippy::missing_panics_doc)]
    pub async fn stop(mut self) -> Result<(), TaskError> {
        // By taking the tx, we ensure Drop won't try to send it again.
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }

        // Taking the task ensures that is_running() returns false from here on.
        if let Some(task) = self.task.take() {
            return task
                .await
                .map_err(|_| TaskError::from(Error::TaskPanicked))?;
        }

        Ok(())
    }

    /// Check if the subscription task is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }
}

impl<StoreError, TaskError> Drop for SubscriptionHandle<StoreError, TaskError>
where
    StoreError: std::error::Error + 'static,
    TaskError: From<Error<StoreError>>,
{
    fn drop(&mut self) {
        if self.is_running() {
            tracing::warn!(
                "subscription handle dropped without stop(); signaling background task to stop"
            );
            if let Some(tx) = self.stop_tx.take() {
                let _ = tx.send(());
            }
        }
    }
}

/// A running subscription: a live read model plus an opt-in stream of updates.
///
/// Read the materialised state at any time with [`current`](Self::current), or
/// await a write with [`wait_for`](Self::wait_for) /
/// [`read_after`](Self::read_after). For reactive consumers,
/// [`updates`](Self::updates) hands back the current state together with a
/// [`Stream`] that yields the latest state whenever it changes. Call [`stop()`]
/// for graceful shutdown.
///
/// [`stop()`]: Self::stop
pub struct Subscription<P, Cp, StoreError>
where
    StoreError: std::error::Error + 'static,
{
    /// Latest checkpoint the runtime has processed (`None` until the first
    /// event). Drives [`processed`](Self::processed) and
    /// [`wait_for`](Self::wait_for); closes when the runtime task ends.
    progress: watch::Receiver<Option<Cp>>,
    /// Latest projection state the runtime has applied, seeded with the resume
    /// baseline. Closes when the runtime task ends, which ends every
    /// [`updates`](Self::updates) stream.
    state: watch::Receiver<P>,
    handle: SubscriptionHandle<StoreError>,
}

impl<P, Cp, StoreError> Subscription<P, Cp, StoreError>
where
    StoreError: std::error::Error + 'static,
{
    /// Stop the subscription gracefully and wait for it to finish.
    ///
    /// # Errors
    ///
    /// Returns the subscription's error if it failed before being stopped.
    pub async fn stop(self) -> Result<(), Error<StoreError>>
    where
        P: Send + Sync,
        Cp: Send + Sync,
        StoreError: Send,
    {
        self.handle.stop().await
    }

    /// Check if the subscription task is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.handle.is_running()
    }

    /// The latest checkpoint this subscription has processed, or `None` if it
    /// has not yet applied any event past its starting point.
    ///
    /// This is a non-blocking snapshot of read-side progress. To *wait* for a
    /// specific point, use [`wait_for`](Self::wait_for).
    #[must_use]
    pub fn processed(&self) -> Option<Cp>
    where
        Cp: Clone,
    {
        self.progress.borrow().clone()
    }

    /// The latest projection state the subscription has applied.
    ///
    /// A non-blocking read of the live read model that does **not** consume the
    /// update stream, so it composes with [`wait_for`](Self::wait_for): await a
    /// write's [`ConsistencyToken`], then call `current()` to observe a read
    /// model guaranteed to reflect that write.
    #[must_use]
    pub fn current(&self) -> P
    where
        P: Clone,
    {
        self.state.borrow().clone()
    }

    /// The current state, plus a [`Stream`] that yields the latest state
    /// whenever it changes.
    ///
    /// Events processed before this call, including the catch-up phase, are
    /// already in the returned state. The stream carries everything after it.
    ///
    /// Items are *states*, not individual events: if several events are applied
    /// before the consumer polls again, it sees only the newest state. A slow
    /// consumer therefore never holds up the subscription or builds up a queue.
    /// To act on every event, use a [`Reactor`](crate::reactor::Reactor).
    ///
    /// The stream ends when the subscription stops, whether through
    /// [`stop`](Self::stop) or a failure. Call [`stop`](Self::stop) to surface
    /// the underlying error.
    pub fn updates(&self) -> (P, impl Stream<Item = P> + Send + 'static)
    where
        P: Clone + Send + Sync + 'static,
    {
        let mut state = self.state.clone();
        let current = state.borrow_and_update().clone();
        (current, WatchStream::from_changes(state))
    }

    /// Wait for `token`, then return the latest projection state.
    ///
    /// This is the convenience read-your-writes path for subscription-fed read
    /// models: pass the optional token returned by a
    /// [`tracked`](crate::command::Command::tracked) command or by
    /// `consistency_token`, and this
    /// method waits only when there is something to wait for. It then returns
    /// [`current`](Self::current) without consuming the update stream.
    ///
    /// Use [`wait_for`](Self::wait_for) directly when you need only the
    /// progress barrier, or when you want to await several tokens before
    /// performing one or more reads.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::SubscriptionStopped`] if the runtime stops before
    /// reaching the requested token.
    pub async fn read_after(&self, token: Option<ConsistencyToken<Cp>>) -> Result<P, WaitError>
    where
        P: Clone + Send + Sync,
        Cp: PartialOrd + Send + Sync,
        StoreError: Send,
    {
        if let Some(token) = token {
            self.wait_for(token).await?;
        }

        Ok(self.current())
    }

    /// Wait until this subscription has processed at least up to `token`.
    ///
    /// This bridges CQRS eventual consistency into a read-your-writes
    /// guarantee: after a write, obtain a token from
    /// [`Repository::consistency_token`](crate::repository::Repository::consistency_token),
    /// await it here, then query the read model — it will reflect the write.
    ///
    /// Resolves immediately if the subscription has already advanced past
    /// `token` (including writes this projection does not subscribe to, whose
    /// tokens never exceed the latest relevant checkpoint). The returned future
    /// carries no timeout; wrap it in `tokio::time::timeout` or `select!` to
    /// bound the wait. Waking is event-driven (no polling): the future is
    /// notified only when the runtime advances.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::SubscriptionStopped`] if the runtime stops before
    /// reaching `token`. Call [`stop`](Self::stop) afterwards to surface the
    /// underlying failure, if any.
    pub async fn wait_for(&self, token: ConsistencyToken<Cp>) -> Result<(), WaitError>
    where
        P: Send + Sync,
        Cp: PartialOrd + Send + Sync,
        StoreError: Send,
    {
        let target = token.checkpoint();
        let mut progress = self.progress.clone();
        progress
            .wait_for(|processed| processed.as_ref().is_some_and(|cp| cp >= target))
            .await
            .map(|_| ())
            .map_err(|_| WaitError::SubscriptionStopped)
    }
}

/// Whether a subscription saves its projection: [`NoSnapshots`] or
/// [`Snapshots`].
///
/// This is a separate trait from [`SnapshotStore`] so that projections need
/// serde support only when snapshots are enabled.
#[doc(hidden)]
pub trait ProjectionSnapshots<S: SubscribableStore, P: Projection>: private::Sealed {
    /// Load the saved projection and its checkpoint, or start from `P::init`.
    fn load(
        &self,
        instance_id: &P::InstanceId,
    ) -> impl Future<Output = (P, Option<S::Checkpoint>)> + Send;

    /// Save the projection if enough events have been applied since the last
    /// save. Failures are logged and retried after the next event, as they only
    /// mean replaying more events after a restart.
    fn save_if_due(
        &self,
        instance_id: &P::InstanceId,
        events_since: &mut u64,
        checkpoint: &S::Checkpoint,
        projection: &P,
    ) -> impl Future<Output = ()> + Send;
}

impl<S, P> ProjectionSnapshots<S, P> for NoSnapshots<S::Checkpoint>
where
    S: SubscribableStore,
    P: Projection + Send + Sync,
    P::InstanceId: Sync,
{
    fn load(
        &self,
        instance_id: &P::InstanceId,
    ) -> impl Future<Output = (P, Option<S::Checkpoint>)> + Send {
        std::future::ready((P::init(instance_id), None))
    }

    fn save_if_due(
        &self,
        _instance_id: &P::InstanceId,
        _events_since: &mut u64,
        _checkpoint: &S::Checkpoint,
        _projection: &P,
    ) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

impl<S, P, SS> ProjectionSnapshots<S, P> for Snapshots<SS>
where
    S: SubscribableStore,
    P: Projection + Serialize + DeserializeOwned + Send + Sync,
    P::InstanceId: Sync,
    SS: SnapshotStore<P::InstanceId, Position = S::Checkpoint> + Sync,
{
    async fn load(&self, instance_id: &P::InstanceId) -> (P, Option<S::Checkpoint>) {
        load_snapshot(&self.store, instance_id).await
    }

    async fn save_if_due(
        &self,
        instance_id: &P::InstanceId,
        events_since: &mut u64,
        checkpoint: &S::Checkpoint,
        projection: &P,
    ) {
        let snapshot = Snapshot {
            position: checkpoint.clone(),
            data: projection,
        };
        if let Err(error) = self
            .save_if_due(P::KIND, instance_id, events_since, snapshot)
            .await
        {
            tracing::warn!(%error, "failed to store projection snapshot");
        }
    }
}

/// Builder for configuring and starting a subscription.
///
/// Created via [`Repository::subscribe()`]. Call [`start()`] to begin
/// processing events and obtain a stream of projection updates.
///
/// [`Repository::subscribe()`]: crate::repository::Repository::subscribe
/// [`start()`]: Builder::start
pub struct Builder<S, P, M>
where
    S: EventStore,
    P: Projection,
{
    store: S,
    snapshots: M,
    instance_id: P::InstanceId,
}

impl<S, P, M> Builder<S, P, M>
where
    S: SubscribableStore + Clone + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    P: Projection<Id = S::Id, Metadata = S::Metadata> + Send + Sync + 'static,
    P::InstanceId: Clone + Send + Sync + 'static,
    P::Metadata: Send,
    M: ProjectionSnapshots<S, P> + Send + Sync + 'static,
{
    /// Create a builder. Called internally by [`Repository::subscribe`].
    pub(crate) const fn new(store: S, snapshots: M, instance_id: P::InstanceId) -> Self {
        Self {
            store,
            snapshots,
            instance_id,
        }
    }

    /// Persist the projection and its progress to `store` when `policy` says
    /// so, for a faster restart.
    ///
    /// The store is keyed by `P::InstanceId`.
    pub fn with_snapshots<SS>(
        self,
        store: SS,
        policy: snapshot::Policy,
    ) -> Builder<S, P, Snapshots<SS>>
    where
        P: Serialize + DeserializeOwned,
        SS: SnapshotStore<P::InstanceId, Position = S::Checkpoint>,
    {
        Builder {
            store: self.store,
            snapshots: Snapshots::new(store, policy),
            instance_id: self.instance_id,
        }
    }

    /// Start the subscription.
    ///
    /// This method returns only after catch-up completes.
    ///
    /// Spawns a background task that:
    /// 1. Loads the most recent snapshot and its checkpoint (if available)
    /// 2. Subscribes to the event stream from that checkpoint
    /// 3. Replays historical events (catch-up phase)
    /// 4. Waits until catch-up is complete
    /// 5. Continues processing live events and yielding projection updates
    ///
    /// # Errors
    ///
    /// Returns an error if the initial snapshot load or stream setup fails.
    ///
    /// # Type Requirements
    ///
    /// `P` must implement [`Clone`] because each stream item yields an owned
    /// snapshot of the projection state.
    pub async fn start(self) -> Result<Subscription<P, S::Checkpoint, S::Error>, Error<S::Error>>
    where
        P: Clone,
    {
        let Self {
            store,
            snapshots,
            instance_id,
        } = self;

        // Resume from the persisted checkpoint, if any.
        let (projection, from_checkpoint) = snapshots.load(&instance_id).await;

        let (state_tx, state) = watch::channel(projection.clone());

        // Read-your-writes progress channel. Seeded with the resume checkpoint
        // so `processed()`/`wait_for()` account for the snapshot baseline. The
        // background task advances it as it processes events; when the task
        // ends the sender drops, waking any waiters with `SubscriptionStopped`.
        let (progress_tx, progress_rx) = watch::channel(from_checkpoint.clone());

        // Filters are position-free: the subscription cursor is the checkpoint,
        // passed to `subscribe` directly rather than baked into the filters.
        let routes = P::filters::<S>(&instance_id).routes;
        let event_filters = routes.event_filters();

        // Snapshot the catch-up target before subscribing.
        let catchup_target = store
            .current_checkpoint(&event_filters)
            .await
            .map_err(Error::Store)?;

        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();

        // `caught_up` is true from the start when there is nothing to replay;
        // the catch-up and live phases otherwise share a single loop in `run`.
        let caught_up = catchup_target.is_none() || from_checkpoint >= catchup_target;

        let strategy = ProjectionStrategy {
            snapshots,
            instance_id,
            routes,
            projection,
            state_tx,
            events_since_snapshot: 0,
        };

        let runner = EventRunner {
            strategy,
            progress_tx,
            catchup_target,
            // `last_checkpoint` tracks matching events; `observed` is the
            // global progress cursor (max of matching checkpoints and
            // frontiers). They start equal at the resume point but diverge as
            // filtered-out writes advance `observed` for `wait_for` without
            // moving `last_checkpoint`.
            last_checkpoint: from_checkpoint.clone(),
            observed: from_checkpoint.clone(),
            caught_up,
        };

        let task =
            tokio::spawn(runner.run(store, event_filters, from_checkpoint, stop_rx, ready_tx));

        match ready_rx.await {
            Ok(()) => Ok(Subscription {
                progress: progress_rx,
                state,
                handle: SubscriptionHandle {
                    stop_tx: Some(stop_tx),
                    task: Some(task),
                    store_error: PhantomData,
                },
            }),
            Err(_) => match task.await {
                Ok(Ok(())) => Err(Error::CatchupInterrupted),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(Error::TaskPanicked),
            },
        }
    }
}

/// Result of per-event strategy work in the shared runner.
pub(crate) enum RunEventOutcome {
    /// Event work completed and progress can be persisted/advanced.
    Processed,
    /// A cooperative stop was requested while the strategy was working.
    Stop,
}

/// Per-consumer strategy plugged into the shared catch-up + live event runner.
pub(crate) trait RunStrategy<S>: Send
where
    S: SubscribableStore,
{
    /// Error surfaced by this consumer.
    type Error: From<Error<S::Error>> + Send + 'static;

    /// Handle one already-deduplicated matching event.
    fn on_event<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        event: &'a StoredEvent<S::Id, S::Position, S::Data, S::Metadata>,
        store: &'a S,
        stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a;

    /// Persist progress if the snapshot policy says so. Called after each
    /// successful event, and once more on shutdown without `stop_rx`.
    /// Strategies decide whether to retry a failure, and whether it is fatal.
    fn persist<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        stop_rx: Option<&'a mut tokio::sync::oneshot::Receiver<()>>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a;
}

/// Shared background runner for catch-up + live subscriptions.
pub(crate) struct EventRunner<S, Strategy>
where
    S: SubscribableStore,
    Strategy: RunStrategy<S>,
{
    pub(crate) strategy: Strategy,
    pub(crate) progress_tx: watch::Sender<Option<S::Checkpoint>>,
    pub(crate) catchup_target: Option<S::Checkpoint>,
    pub(crate) last_checkpoint: Option<S::Checkpoint>,
    pub(crate) observed: Option<S::Checkpoint>,
    pub(crate) caught_up: bool,
}

impl<S, Strategy> EventRunner<S, Strategy>
where
    S: SubscribableStore + Clone + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    Strategy: RunStrategy<S> + 'static,
{
    /// Drive the shared catch-up + live loop until stopped or the stream ends.
    pub(crate) async fn run(
        mut self,
        store: S,
        event_filters: Vec<EventFilter<S::Id, S::Position>>,
        from_checkpoint: Option<S::Checkpoint>,
        mut stop_rx: tokio::sync::oneshot::Receiver<()>,
        ready_tx: tokio::sync::oneshot::Sender<()>,
    ) -> Result<(), Strategy::Error> {
        let mut ready_tx = Some(ready_tx);
        if self.caught_up {
            signal(&mut ready_tx);
        }

        let mut stream = store.subscribe(&event_filters, from_checkpoint);

        loop {
            tokio::select! {
                biased;
                _ = &mut stop_rx => {
                    tracing::debug!("subscription stopped");
                    break;
                }
                item = stream.next() => {
                    let Some(result) = item else {
                        tracing::debug!("subscription stream ended");
                        break;
                    };
                    if matches!(
                        self
                        .handle_delivery(result, &store, &mut stop_rx, &mut ready_tx)
                        .await?,
                        RunEventOutcome::Stop
                    ) {
                        tracing::debug!("subscription stopped during event handling");
                        break;
                    }
                }
            }
        }

        if let Some(checkpoint) = &self.last_checkpoint {
            self.strategy.persist(checkpoint, None).await?;
        }
        Ok(())
    }

    /// Apply one stream item: advance the global cursor on a frontier, or
    /// deduplicate, dispatch, advance progress, signal catch-up readiness, and
    /// persist progress on a matching event.
    async fn handle_delivery(
        &mut self,
        result: Result<Delivery<S>, S::Error>,
        store: &S,
        stop_rx: &mut tokio::sync::oneshot::Receiver<()>,
        ready_tx: &mut Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Result<RunEventOutcome, Strategy::Error> {
        let checkpoint = match result.map_err(Error::Store)? {
            Delivery::Frontier(frontier) => {
                // No event: advance global progress only.
                advance_observed(&mut self.observed, &self.progress_tx, frontier);
                return Ok(RunEventOutcome::Processed);
            }
            Delivery::Event(delivery) => {
                // Checkpoint-based deduplication (delivery order is strictly
                // increasing in checkpoint).
                if let Some(ref lc) = self.last_checkpoint
                    && delivery.checkpoint <= *lc
                {
                    return Ok(RunEventOutcome::Processed);
                }

                let outcome = self
                    .strategy
                    .on_event(&delivery.checkpoint, &delivery.event, store, stop_rx)
                    .await?;
                if matches!(outcome, RunEventOutcome::Stop) {
                    return Ok(RunEventOutcome::Stop);
                }
                delivery.checkpoint
            }
        };

        self.last_checkpoint = Some(checkpoint.clone());
        let outcome = self.strategy.persist(&checkpoint, Some(stop_rx)).await?;
        if matches!(outcome, RunEventOutcome::Stop) {
            return Ok(RunEventOutcome::Stop);
        }

        advance_observed(&mut self.observed, &self.progress_tx, checkpoint);

        // Signal readiness once we've replayed up to the target.
        if !self.caught_up
            && (self.catchup_target.is_none() || self.last_checkpoint >= self.catchup_target)
        {
            self.caught_up = true;
            signal(ready_tx);
        }

        Ok(RunEventOutcome::Processed)
    }
}

/// Projection-specific work plugged into the shared runner.
struct ProjectionStrategy<S, P, M>
where
    S: EventStore,
    P: Projection<Id = S::Id>,
{
    snapshots: M,
    instance_id: P::InstanceId,
    routes: Routes<S, EventHandler<P, S>>,
    projection: P,
    state_tx: watch::Sender<P>,
    events_since_snapshot: u64,
}

// The strategy futures must be `Send` (the runner spawns them), which an
// `async fn` return cannot express; the explicit `-> impl Future + Send` is
// required, so `manual_async_fn` does not apply here.
#[allow(clippy::manual_async_fn)]
impl<S, P, M> RunStrategy<S> for ProjectionStrategy<S, P, M>
where
    S: SubscribableStore + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    P: Projection<Id = S::Id, Metadata = S::Metadata> + Clone + Send + Sync + 'static,
    P::InstanceId: Send + Sync + 'static,
    P::Metadata: Send,
    M: ProjectionSnapshots<S, P> + Send + Sync + 'static,
{
    type Error = Error<S::Error>;

    fn on_event<'a>(
        &'a mut self,
        _checkpoint: &'a S::Checkpoint,
        event: &'a StoredEvent<S::Id, S::Position, S::Data, S::Metadata>,
        store: &'a S,
        _stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a {
        async move {
            // Unknown kinds are ignored: filters can intentionally include
            // wider sets than this projection currently handles.
            for handler in self.routes.handlers_for(event) {
                apply_handler(handler, &mut self.projection, event, store)?;
            }

            self.events_since_snapshot += 1;

            // Published before the runner advances `wait_for` progress, so a
            // waiter that wakes always observes this state.
            self.state_tx.send_replace(self.projection.clone());

            Ok(RunEventOutcome::Processed)
        }
    }

    fn persist<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        _stop_rx: Option<&'a mut tokio::sync::oneshot::Receiver<()>>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a {
        async move {
            self.snapshots
                .save_if_due(
                    &self.instance_id,
                    &mut self.events_since_snapshot,
                    checkpoint,
                    &self.projection,
                )
                .await;
            Ok(RunEventOutcome::Processed)
        }
    }
}

/// Signal one-time catch-up readiness, consuming the sender so later calls are
/// no-ops. A dropped receiver is ignored.
fn signal(ready_tx: &mut Option<tokio::sync::oneshot::Sender<()>>) {
    if let Some(tx) = ready_tx.take() {
        let _ = tx.send(());
    }
}

/// Advance `observed` to `candidate` when it is greater, publishing the new
/// global progress cursor to [`Subscription::wait_for`] waiters. `send_replace`
/// ignores a dropped receiver.
fn advance_observed<Cp>(
    observed: &mut Option<Cp>,
    progress_tx: &watch::Sender<Option<Cp>>,
    candidate: Cp,
) where
    Cp: Ord + Clone,
{
    if observed.as_ref().is_none_or(|current| candidate > *current) {
        *observed = Some(candidate);
        progress_tx.send_replace(observed.clone());
    }
}

/// Load the latest projection snapshot, falling back to `P::init`.
///
/// Snapshot load failures are logged and treated as cache misses so the caller
/// can still start from event replay.
pub(crate) async fn load_snapshot<P, SS>(
    snapshots: &SS,
    instance_id: &P::InstanceId,
) -> (P, Option<SS::Position>)
where
    P: Projection + DeserializeOwned,
    P::InstanceId: Sync,
    SS: SnapshotStore<P::InstanceId>,
{
    let snapshot_result = snapshots
        .load::<P>(P::KIND, instance_id)
        .await
        .inspect_err(|e| {
            tracing::error!(error = %e, "failed to load subscription snapshot");
        })
        .ok()
        .flatten();

    if let Some(snapshot) = snapshot_result {
        (snapshot.data, Some(snapshot.position))
    } else {
        (P::init(instance_id), None)
    }
}

/// Apply one decoded handler closure and normalise its error into
/// [`Error`].
fn apply_handler<P, S>(
    handler: &crate::projection::EventHandler<P, S>,
    projection: &mut P,
    stored: &StoredEvent<S::Id, S::Position, S::Data, S::Metadata>,
    store: &S,
) -> Result<(), Error<S::Error>>
where
    P: Projection<Id = S::Id, Metadata = S::Metadata>,
    S: EventStore,
{
    (handler)(projection, stored, store)
        .map_err(|error| Error::EventDecode(error.into_decode_error()))
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, io};

    use super::*;

    #[test]
    fn runner_error_store_displays() {
        let err: Error<io::Error> = Error::Store(io::Error::other("test"));
        assert!(err.to_string().contains("store error"));
        assert!(err.source().is_some());
    }

    #[test]
    fn runner_error_task_panicked_displays() {
        let err: Error<io::Error> = Error::TaskPanicked;
        assert!(err.to_string().contains("panicked"));
    }

    #[test]
    fn subscription_not_alive_after_stop_consumes_task_handle() {
        let handle: SubscriptionHandle<io::Error> = SubscriptionHandle {
            stop_tx: None,
            task: None,
            store_error: PhantomData,
        };
        assert!(!handle.is_running());
    }

    #[test]
    fn runner_error_event_decode_has_source() {
        let inner = crate::event::DecodeError::Store(io::Error::other("bad bytes"));
        let err: Error<io::Error> = Error::EventDecode(inner);
        assert!(err.to_string().contains("decode event"));
        assert!(err.source().is_some());
    }

    #[test]
    fn runner_error_catchup_interrupted_displays() {
        let err: Error<io::Error> = Error::CatchupInterrupted;
        assert!(err.to_string().contains("catch-up"));
    }

    #[test]
    fn await_error_subscription_stopped_displays() {
        let err = WaitError::SubscriptionStopped;
        assert!(err.to_string().contains("stopped"));
    }
}
