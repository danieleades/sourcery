//! Push-based projection subscriptions, and the runner they share with
//! reactors.

use std::{
    fmt::{Debug, Display},
    future::Future,
    marker::PhantomData,
    pin::pin,
};

use futures_core::Stream;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{sync::watch, task::JoinHandle};
use tokio_stream::{StreamExt, wrappers::WatchStream};
use tracing::{Instrument as _, Span};
use uuid::Uuid;

use crate::{
    event,
    projection::{self, EventHandler, Projection, Routes},
    repository::private,
    snapshot::{self, Snapshot},
};

/// A stored event paired with the [`Checkpoint`](event::Store::Checkpoint)
/// that marks its place in the order of delivery.
///
/// The `event` is the ordinary [`event::Envelope`]; the `checkpoint` is the
/// opaque, ordered cursor a subscriber persists to resume later.
pub struct Checkpointed<S: Store + ?Sized> {
    /// Cursor marking this event's position in the delivery stream.
    pub checkpoint: S::Checkpoint,
    /// The delivered event.
    pub event: event::Of<S>,
}

/// An item yielded by [`Store::subscribe`]: either a matching event
/// or a global progress frontier.
///
/// Server-side filtering means non-matching events never reach the subscriber,
/// so their checkpoints cannot be observed from the event stream. [`Frontier`]
/// closes that gap: it reports the highest *stable* global checkpoint through
/// which the store guarantees no (further) matching event exists, letting a
/// subscriber advance a global progress cursor across filtered-out events. This
/// is what makes [`Running::wait_for`] resolve a global
/// [`ConsistencyToken`] instead of stalling when a write does not touch the
/// projection's filter.
///
/// A `Frontier` carries no event and must not apply a handler, emit an update,
/// or trigger a snapshot — it only advances global progress.
///
/// [`Frontier`]: Delivery::Frontier
pub enum Delivery<S: Store + ?Sized> {
    /// A filter-matching event at its delivery checkpoint.
    Event(Checkpointed<S>),
    /// No (further) matching event exists through this stable global
    /// checkpoint; advance global progress to here.
    Frontier(S::Checkpoint),
}

/// An opaque, ordered marker for a point in a store's order of delivery, used
/// to bridge CQRS eventual consistency into read-your-writes.
///
/// A token is produced *after a write* by
/// [`Repository::consistency_token`](crate::repository::Repository::consistency_token)
/// and consumed by [`Running::wait_for`], which blocks until a read-side
/// subscription has processed at least up to that point. Awaiting a token
/// before querying a subscription-fed read model guarantees the model reflects
/// the write — turning an eventually-consistent projection into a monotonic,
/// read-your-writes one on demand.
///
/// The token wraps a store's [`Checkpoint`](event::Store::Checkpoint), so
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

/// Error returned when waiting for a subscription or reactor to process some
/// events, which it now never will.
#[derive(Debug, thiserror::Error)]
pub enum WaitError {
    /// It stopped before processing those events.
    ///
    /// To find out why, call [`Running::stop`] or
    /// [`Running::stop`](crate::reactor::Running::stop).
    #[error("stopped before processing the requested events")]
    Stopped,
}

/// A store that supports push-based event subscriptions.
///
/// Extends [`event::Store`] with a `subscribe` method that returns a stream of
/// events. The stream replays historical events first, then yields live events
/// as they are committed.
///
/// This is a separate trait (not on [`event::Store`] directly) because not all
/// stores support push notifications. The in-memory store uses
/// `tokio::sync::broadcast`; the `PostgreSQL` store uses `LISTEN/NOTIFY`.
///
/// Subscription delivery order comes from [`Checkpoint`](event::Store::Checkpoint), not
/// from [`event::Store::Position`], so a store with per-stream (or `()`)
/// positions can still be subscribable.
///
/// # Checkpoints versus positions
///
/// A subscription cursor is **not** an [`event::Store::Position`]. `Position`
/// is the per-stream version assigned at write time; it is dense per stream but
/// not a safe global subscription cursor on stores where positions become
/// visible out of assignment order (e.g. from a database sequence).
/// [`Checkpoint`](event::Store::Checkpoint) is a store-defined, opaque, ordered cursor
/// that advances in *delivery* order and is gap-free for resumption.
// ANCHOR: subscription_store_trait
pub trait Store: event::Store {
    /// Subscribe to events matching the given filters.
    ///
    /// Returns a stream that:
    /// 1. Yields all historical events after `from` (catch-up phase)
    /// 2. Yields live events as they are committed (live phase)
    ///
    /// The stream must never end. If it does, the subscription or reactor stops
    /// with [`Error::StreamEnded`].
    ///
    /// `from` is **exclusive**: the stream yields events strictly *after* the
    /// given checkpoint. Pass `None` to start from the beginning.
    ///
    /// The stream can outlive `filters`, so an implementation must copy what it
    /// needs from them.
    ///
    /// **Delivery guarantee**: matching events ([`Delivery::Event`]) are
    /// delivered at-least-once in strictly increasing
    /// [`Checkpoint`](event::Store::Checkpoint) order. The stream may yield duplicate
    /// events during the catch-up-to-live transition; the subscription loop
    /// deduplicates by checkpoint.
    ///
    /// **Frontier guarantee**: whenever the stream has delivered every matching
    /// event through some stable global checkpoint `F` and is about to idle, it
    /// yields [`Delivery::Frontier(F)`](Delivery::Frontier). `F` must be chosen
    /// so that no matching event with checkpoint `<= F` can ever be delivered
    /// afterwards (i.e. `F` is below the store's stability boundary). This lets
    /// subscribers advance a *global* progress cursor across filtered-out
    /// events, which [`Running::wait_for`] relies on. Stores that
    /// cannot cheaply compute a frontier may omit it, at the cost of
    /// `wait_for` stalling for tokens beyond the projection's own events.
    fn subscribe(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        from: Option<Self::Checkpoint>,
    ) -> impl Stream<Item = Result<Delivery<Self>, Self::Error>> + Send + '_;

    /// How far history is final: no event can appear at or before this
    /// checkpoint any more, and any load that starts now sees all that did.
    ///
    /// It doesn't have to be the checkpoint of an event. This must not wait
    /// long for transactions that are still running. A store that can't tell
    /// may return an earlier checkpoint, or `None`. Then less can be saved in a
    /// snapshot, or nothing.
    ///
    /// # Errors
    ///
    /// Returns a store-specific error when the query fails.
    fn frontier(
        &self,
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send;

    /// Load the committed events that match `filters`, in checkpoint order:
    /// those strictly after `after`, up to and including `up_to`. `None` means
    /// no limit.
    ///
    /// As with [`load_events`](event::Store::load_events), the events must all
    /// come from one consistent view of the store.
    ///
    /// # Errors
    ///
    /// Yields a store-specific error when loading fails.
    fn load_range(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        after: Option<&Self::Checkpoint>,
        up_to: Option<&Self::Checkpoint>,
    ) -> impl Stream<Item = Result<event::Of<Self>, Self::Error>> + Send;

    /// The largest checkpoint currently reachable by catch-up for `filters`.
    ///
    /// Used to decide when a freshly started subscription has finished
    /// replaying history. Returns `None` when no matching events exist.
    ///
    /// # Errors
    ///
    /// Returns a store-specific error when the query fails.
    fn latest_matching_checkpoint(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
    ) -> impl Future<Output = Result<Option<Self::Checkpoint>, Self::Error>> + Send;

    /// The latest committed [`Checkpoint`](event::Store::Checkpoint) across *all*
    /// events, ignoring filters; `None` when the store is empty.
    ///
    /// This mints a global, projection-independent read-your-writes token: call
    /// it after a write to capture "the log now includes my commit", then await
    /// the token on any subscription via [`Running::wait_for`]. Unlike
    /// [`latest_matching_checkpoint`](Self::latest_matching_checkpoint), it is unfiltered, so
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
// ANCHOR_END: subscription_store_trait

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
    /// The store's event stream ended, though it should go on for ever.
    #[error("the store's event stream ended")]
    StreamEnded,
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
/// for graceful shutdown. Dropping this stops the subscription.
///
/// [`stop()`]: Self::stop
#[must_use = "dropping this stops the subscription"]
pub struct Running<P, Cp, StoreError>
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

impl<P, Cp, StoreError> Running<P, Cp, StoreError>
where
    StoreError: std::error::Error + 'static,
{
    /// Stop the subscription gracefully and wait for it to finish.
    ///
    /// If it has snapshots, this saves one of anything new, even if the policy
    /// says that none is due yet. The exception is
    /// [`Policy::Never`](snapshot::Policy::Never). A snapshot that can't be
    /// saved is logged and ignored.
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

    /// Wait for the subscription to stop by itself, which means that it has
    /// failed.
    ///
    /// This never resolves while the subscription is healthy, so use it in
    /// `select!` with whatever else your application is waiting for. Then call
    /// [`stop`](Self::stop) to find out what went wrong.
    pub async fn stopped(&self)
    where
        Cp: Send + Sync,
        P: Send + Sync,
        StoreError: Send,
    {
        // The task holds the sender, so this closes however the task ends.
        let mut progress = self.progress.clone();
        while progress.changed().await.is_ok() {}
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
    /// [`tracked`](crate::command::Builder::tracked) command or by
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
    /// Returns [`WaitError::Stopped`] if the runtime stops before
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
    /// Returns [`WaitError::Stopped`] if the runtime stops before
    /// reaching `token`. Call [`stop`](Self::stop) afterwards to surface the
    /// underlying failure, if any.
    pub async fn wait_for(&self, token: ConsistencyToken<Cp>) -> Result<(), WaitError>
    where
        P: Send + Sync,
        Cp: PartialOrd + Send + Sync,
        StoreError: Send,
    {
        wait_until_processed(&self.progress, Some(token.checkpoint())).await
    }
}

/// Whether a subscription saves its projection: [`snapshot::Disabled`] or
/// [`snapshot::Enabled`].
///
/// This is a separate trait from [`snapshot::Store`] so that projections need
/// serde support only when snapshots are enabled.
#[doc(hidden)]
pub trait ProjectionSnapshots<S: Store, P: Projection>: private::Sealed {
    /// Load the saved projection and its checkpoint, or start from `P::init`.
    fn load(
        &self,
        instance_id: &P::InstanceId,
    ) -> impl Future<Output = (P, Option<S::Checkpoint>)> + Send;

    /// When to save.
    fn policy(&self) -> snapshot::Policy;

    /// Save the projection, and return whether that worked. A failure is only
    /// logged, as all it means is replaying more events after a restart.
    fn save(
        &self,
        instance_id: &P::InstanceId,
        checkpoint: &S::Checkpoint,
        projection: &P,
    ) -> impl Future<Output = bool> + Send;
}

impl<S, P> ProjectionSnapshots<S, P> for snapshot::Disabled<S::Checkpoint>
where
    S: Store,
    P: Projection + Send + Sync,
    P::InstanceId: Sync,
{
    fn load(
        &self,
        instance_id: &P::InstanceId,
    ) -> impl Future<Output = (P, Option<S::Checkpoint>)> + Send {
        std::future::ready((P::init(instance_id), None))
    }

    fn policy(&self) -> snapshot::Policy {
        snapshot::Policy::Never
    }

    fn save(
        &self,
        _instance_id: &P::InstanceId,
        _checkpoint: &S::Checkpoint,
        _projection: &P,
    ) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }
}

impl<S, P, SS> ProjectionSnapshots<S, P> for snapshot::Enabled<SS>
where
    S: Store,
    S::Id: Display,
    P: Projection<AggregateId = S::Id, Metadata = S::Metadata>
        + Serialize
        + DeserializeOwned
        + Send
        + Sync,
    P::InstanceId: Sync,
    SS: for<'a> snapshot::Store<projection::SnapshotId<'a, P::InstanceId>, Position = S::Checkpoint>,
{
    async fn load(&self, instance_id: &P::InstanceId) -> (P, Option<S::Checkpoint>) {
        let id = projection::SnapshotId::new::<P, S>(instance_id);
        load_snapshot::<P, S, SS>(&self.store, &id).await
    }

    fn policy(&self) -> snapshot::Policy {
        self.policy
    }

    async fn save(
        &self,
        instance_id: &P::InstanceId,
        checkpoint: &S::Checkpoint,
        projection: &P,
    ) -> bool {
        let id = projection::SnapshotId::new::<P, S>(instance_id);
        let snapshot = Snapshot {
            position: checkpoint.clone(),
            data: projection,
        };
        self.store
            .save(P::KIND, &id, snapshot)
            .await
            .inspect_err(|error| tracing::warn!(%error, "failed to store projection snapshot"))
            .is_ok()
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
    S: event::Store,
    P: Projection,
{
    store: S,
    snapshots: M,
    instance_id: P::InstanceId,
}

impl<S, P, M> Builder<S, P, M>
where
    S: Store + Clone + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    P: Projection<AggregateId = S::Id, Metadata = S::Metadata> + Send + Sync + 'static,
    P::InstanceId: Clone + Send + Sync + 'static,
    P::Metadata: Send,
    M: ProjectionSnapshots<S, P> + Send + Sync + 'static,
{
    /// Create a builder. Called internally by
    /// [`Repository::subscribe`](crate::repository::Repository::subscribe).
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
    /// The store is keyed by [`projection::SnapshotId`].
    ///
    /// A snapshot is only used if it was saved with the same filters. After you
    /// change which events the projection receives, it starts again from the
    /// first event. A change to how events are applied isn't detected: change
    /// [`Projection::KIND`] for that.
    pub fn with_snapshots<SS>(
        self,
        store: SS,
        policy: snapshot::Policy,
    ) -> Builder<S, P, snapshot::Enabled<SS>>
    where
        S::Id: Display,
        P: Serialize + DeserializeOwned,
        SS: for<'a> snapshot::Store<
                projection::SnapshotId<'a, P::InstanceId>,
                Position = S::Checkpoint,
            >,
    {
        Builder {
            store: self.store,
            snapshots: snapshot::Enabled::new(store, policy),
            instance_id: self.instance_id,
        }
    }

    /// Start the subscription.
    ///
    /// Loads the most recent snapshot, if there is one, then spawns a
    /// background task that applies the events since, and carries on with new
    /// ones as they are committed.
    ///
    /// This returns once every matching event that was committed before the
    /// call has been applied, so [`current`](Running::current) never
    /// returns a state from before then. To limit how long that may take, put
    /// a timeout around this call. Dropping the future stops the task.
    ///
    /// # Errors
    ///
    /// Returns an error if the store fails, or if an event can't be decoded. A
    /// snapshot that can't be loaded is logged and ignored.
    ///
    /// # Type Requirements
    ///
    /// `P` must implement [`Clone`] because each stream item yields an owned
    /// snapshot of the projection state.
    pub async fn start(self) -> Result<Running<P, S::Checkpoint, S::Error>, Error<S::Error>>
    where
        P: Clone,
        // For the logs
        P::InstanceId: Debug,
    {
        let Self {
            store,
            snapshots,
            instance_id,
        } = self;

        // Resume from the persisted checkpoint, if any.
        let (projection, from_checkpoint) = snapshots
            .load(&instance_id)
            .instrument(subscription_span::<P>(&instance_id, None))
            .await;

        let (state_tx, state) = watch::channel(projection.clone());

        // Read-your-writes progress channel. Seeded with the resume checkpoint
        // so `processed()`/`wait_for()` account for the snapshot baseline. The
        // background task advances it as it processes events; when the task
        // ends the sender drops, waking any waiters with `Stopped`.
        let (progress_tx, progress_rx) = watch::channel(from_checkpoint.clone());

        // Filters are position-free: the subscription cursor is the checkpoint,
        // passed to `subscribe` directly rather than baked into the filters.
        let routes = P::filters::<S>(&instance_id).routes;
        let event_filters = routes.event_filters();

        // Snapshot the catch-up target before subscribing.
        let catchup_target = store
            .latest_matching_checkpoint(&event_filters)
            .await
            .map_err(Error::Store)?;

        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();

        let strategy = ProjectionStrategy {
            snapshots,
            instance_id,
            routes,
            projection,
            state_tx,
            events_since_snapshot: 0,
            failed_in: None,
        };

        let runner = EventRunner {
            strategy,
            progress_tx,
            // `last_checkpoint` tracks matching events; `observed` is the
            // global progress cursor (max of matching checkpoints and
            // frontiers). They start equal at the resume point but diverge as
            // filtered-out writes advance `observed` for `wait_for` without
            // moving `last_checkpoint`.
            last_checkpoint: from_checkpoint.clone(),
            observed: from_checkpoint.clone(),
        };

        let task = tokio::spawn(runner.run(store, event_filters, from_checkpoint, stop_rx));

        match wait_until_processed(&progress_rx, catchup_target.as_ref()).await {
            Ok(()) => Ok(Running {
                progress: progress_rx,
                state,
                handle: SubscriptionHandle::new(stop_tx, task),
            }),
            Err(WaitError::Stopped) => match task.await {
                // It returns `Ok` only when asked to stop, which it wasn't.
                Ok(Ok(())) => Err(Error::StreamEnded),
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
    S: Store,
{
    /// Error surfaced by this consumer.
    type Error: From<Error<S::Error>> + Display + Send + 'static;

    /// Handle one already-deduplicated matching event.
    ///
    /// [`save_on_stop`](Self::save_on_stop) is still called after an error, and
    /// must not save anything from the event that failed.
    fn on_event<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        event: &'a event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &'a S,
        stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a;

    /// Save progress if the snapshot policy says so. Called after each
    /// successful event. Strategies decide whether to retry a failure, and
    /// whether it is fatal.
    fn save_if_due<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a;

    /// Save any progress that hasn't been, unless the snapshot policy is
    /// [`Never`](snapshot::Policy::Never). Called once, when stopping or after a
    /// failure, so it makes only one attempt.
    fn save_on_stop<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a;

    /// The span to log the end of the run in. After a failure, that is the span
    /// of whatever failed.
    fn final_span(&mut self) -> Span;
}

/// Shared background runner for catch-up + live subscriptions.
pub(crate) struct EventRunner<S, Strategy>
where
    S: Store,
    Strategy: RunStrategy<S>,
{
    pub(crate) strategy: Strategy,
    pub(crate) progress_tx: watch::Sender<Option<S::Checkpoint>>,
    pub(crate) last_checkpoint: Option<S::Checkpoint>,
    pub(crate) observed: Option<S::Checkpoint>,
}

impl<S, Strategy> EventRunner<S, Strategy>
where
    S: Store + Clone + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    Strategy: RunStrategy<S> + 'static,
{
    /// Drive the consumer until it's asked to stop or fails, then save its
    /// progress. A failure is logged, as nobody may be waiting for the result.
    pub(crate) async fn run(
        mut self,
        store: S,
        event_filters: Vec<event::Filter<S::Id, S::Position>>,
        from_checkpoint: Option<S::Checkpoint>,
        stop_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), Strategy::Error> {
        let result = self
            .run_until_stopped(store, event_filters, from_checkpoint, stop_rx)
            .await;
        let saved = match &self.last_checkpoint {
            Some(checkpoint) => self.strategy.save_on_stop(checkpoint).await,
            None => Ok(()),
        };

        self.strategy.final_span().in_scope(|| {
            if let (Err(_), Err(error)) = (&result, &saved) {
                // The caller only gets the first error.
                tracing::warn!(%error, "failed to save progress after an earlier error");
            }
            let result = result.and(saved);
            match &result {
                Ok(()) => tracing::debug!("stopped"),
                Err(error) => tracing::error!(%error, "stopped because of an error"),
            }
            result
        })
    }

    /// The shared catch-up + live loop. Returns `Ok` only when asked to stop.
    async fn run_until_stopped(
        &mut self,
        store: S,
        event_filters: Vec<event::Filter<S::Id, S::Position>>,
        from_checkpoint: Option<S::Checkpoint>,
        mut stop_rx: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), Strategy::Error> {
        let mut stream = pin!(store.subscribe(&event_filters, from_checkpoint));

        loop {
            tokio::select! {
                biased;
                _ = &mut stop_rx => break Ok(()),
                item = stream.next() => {
                    let Some(result) = item else {
                        break Err(Error::StreamEnded.into());
                    };
                    match self.handle_delivery(result, &store, &mut stop_rx).await {
                        Ok(RunEventOutcome::Processed) => {}
                        Ok(RunEventOutcome::Stop) => break Ok(()),
                        Err(error) => break Err(error),
                    }
                }
            }
        }
    }

    /// Apply one stream item: advance the global cursor on a frontier, or
    /// deduplicate, dispatch, persist and advance progress on a matching event.
    async fn handle_delivery(
        &mut self,
        result: Result<Delivery<S>, S::Error>,
        store: &S,
        stop_rx: &mut tokio::sync::oneshot::Receiver<()>,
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
        let outcome = self.strategy.save_if_due(&checkpoint, stop_rx).await?;
        if matches!(outcome, RunEventOutcome::Stop) {
            return Ok(RunEventOutcome::Stop);
        }

        advance_observed(&mut self.observed, &self.progress_tx, checkpoint);

        Ok(RunEventOutcome::Processed)
    }
}

/// A span for one piece of work, such as saving a snapshot.
///
/// Don't keep it open for the whole life of the subscription, as tools such as
/// OpenTelemetry only receive a span when it closes. Don't create one for every
/// event either: applying an event is so quick that catching up would flood
/// those tools.
fn subscription_span<P>(instance_id: &P::InstanceId, event_id: Option<Uuid>) -> Span
where
    P: Projection,
    P::InstanceId: Debug,
{
    // At the error level, so that filtering out lower ones doesn't remove the
    // kind from errors.
    tracing::error_span!(
        "subscription",
        kind = P::KIND,
        id = ?instance_id,
        event_id = event_id.map(tracing::field::display),
    )
}

/// Projection-specific work plugged into the shared runner.
struct ProjectionStrategy<S, P, M>
where
    S: event::Store,
    P: Projection<AggregateId = S::Id>,
{
    snapshots: M,
    instance_id: P::InstanceId,
    routes: Routes<S, EventHandler<P, S>>,
    projection: P,
    state_tx: watch::Sender<P>,
    events_since_snapshot: u64,
    /// The span of the event that made the subscription fail.
    failed_in: Option<Span>,
}

impl<S, P, M> ProjectionStrategy<S, P, M>
where
    S: Store,
    P: Projection<AggregateId = S::Id>,
    P::InstanceId: Debug,
    M: ProjectionSnapshots<S, P>,
{
    /// Save a snapshot if `policy` says so. If that fails, it's still due after
    /// the next event.
    async fn save_snapshot(&mut self, policy: snapshot::Policy, checkpoint: &S::Checkpoint) {
        if policy.is_due(self.events_since_snapshot)
            && self
                .snapshots
                .save(&self.instance_id, checkpoint, &self.projection)
                .instrument(subscription_span::<P>(&self.instance_id, None))
                .await
        {
            self.events_since_snapshot = 0;
        }
    }
}

// The strategy futures must be `Send` (the runner spawns them), which an
// `async fn` return cannot express; the explicit `-> impl Future + Send` is
// required, so `manual_async_fn` does not apply here.
#[allow(clippy::manual_async_fn)]
impl<S, P, M> RunStrategy<S> for ProjectionStrategy<S, P, M>
where
    S: Store + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    P: Projection<AggregateId = S::Id, Metadata = S::Metadata> + Clone + Send + Sync + 'static,
    P::InstanceId: Debug + Send + Sync + 'static,
    P::Metadata: Send,
    M: ProjectionSnapshots<S, P> + Send + Sync + 'static,
{
    type Error = Error<S::Error>;

    fn on_event<'a>(
        &'a mut self,
        _checkpoint: &'a S::Checkpoint,
        event: &'a event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &'a S,
        _stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a {
        async move {
            for handler in self.routes.handlers_for(event) {
                if let Err(error) = handler(&mut self.projection, event, store) {
                    // An earlier handler may have applied this event already,
                    // so there is nothing that is safe to save.
                    self.events_since_snapshot = 0;
                    let span = subscription_span::<P>(&self.instance_id, Some(event.id));
                    self.failed_in = Some(span);
                    return Err(Error::EventDecode(error));
                }
            }

            self.events_since_snapshot += 1;

            // Published before the runner advances `wait_for` progress, so a
            // waiter that wakes always observes this state.
            self.state_tx.send_replace(self.projection.clone());

            Ok(RunEventOutcome::Processed)
        }
    }

    fn save_if_due<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        _stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a {
        async move {
            self.save_snapshot(self.snapshots.policy(), checkpoint)
                .await;
            Ok(RunEventOutcome::Processed)
        }
    }

    fn save_on_stop<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a {
        async move {
            self.save_snapshot(self.snapshots.policy().on_stop(), checkpoint)
                .await;
            Ok(())
        }
    }

    fn final_span(&mut self) -> Span {
        self.failed_in
            .take()
            .unwrap_or_else(|| subscription_span::<P>(&self.instance_id, None))
    }
}

/// Wait until a runner's progress reaches `target`, where `None` is the start
/// of the log.
///
/// Progress outlives the runner, so this succeeds if the runner reached
/// `target` before it stopped.
pub(crate) async fn wait_until_processed<Cp>(
    progress: &watch::Receiver<Option<Cp>>,
    target: Option<&Cp>,
) -> Result<(), WaitError>
where
    Cp: PartialOrd + Send + Sync,
{
    progress
        .clone()
        .wait_for(|processed| processed.as_ref() >= target)
        .await
        .map(|_| ())
        .map_err(|_| WaitError::Stopped)
}

/// Advance `observed` to `candidate` when it is greater, publishing the new
/// global progress cursor to [`Running::wait_for`] waiters. `send_replace`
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
pub(crate) async fn load_snapshot<P, S, SS>(
    snapshots: &SS,
    id: &projection::SnapshotId<'_, P::InstanceId>,
) -> (P, Option<S::Checkpoint>)
where
    S: Store,
    P: Projection + DeserializeOwned,
    P::InstanceId: Sync,
    SS: for<'a> snapshot::Store<projection::SnapshotId<'a, P::InstanceId>, Position = S::Checkpoint>,
{
    let snapshot = snapshots
        .load::<P>(P::KIND, id)
        .await
        .inspect_err(|error| tracing::error!(%error, "failed to load projection snapshot"))
        .ok()
        .flatten();
    match snapshot {
        Some(Snapshot { position, data }) => (data, Some(position)),
        None => (P::init(id.instance_id), None),
    }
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
    fn runner_error_stream_ended_displays() {
        let err: Error<io::Error> = Error::StreamEnded;
        assert!(err.to_string().contains("stream ended"));
    }

    #[test]
    fn await_error_subscription_stopped_displays() {
        let err = WaitError::Stopped;
        assert!(err.to_string().contains("stopped"));
    }
}
