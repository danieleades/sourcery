//! Write-side event reactors.
//!
//! A reactor consumes the same checkpointed event stream as a projection
//! subscription, but performs side effects instead of folding a read model.
//! With a checkpoint store configured, delivery is at-least-once with resume.

use std::{borrow::Cow, error::Error as StdError, future::Future, pin::Pin, time::Duration};

use serde::de::DeserializeOwned;

use crate::{
    aggregate::Aggregate,
    event,
    event::DomainEvent,
    key::StorageKey,
    projection::{EventContext, Routes},
    snapshot::{self, Snapshot},
    subscription,
    subscription::{
        ConsistencyToken, EventRunner, RunEventOutcome, RunStrategy, SubscriptionHandle,
        wait_until_processed,
    },
};

/// A write-side event handler that declares what it consumes and how to resume.
///
/// A reactor is deliberately stateless from the runtime's perspective. Store
/// immutable handles or configuration in `self`; keep event-derived decision
/// state in aggregates or other durable systems so redelivery is idempotent.
pub trait Reactor: Send + Sync + Sized + 'static {
    /// Stable type identifier used as the checkpoint-store kind.
    const KIND: &'static str;

    /// Raw store stream-key type.
    type AggregateId;
    /// Metadata type expected by this reactor's handlers.
    type Metadata;

    /// Stable checkpoint-store instance id for this logical reactor instance.
    fn checkpoint_id(&self) -> Cow<'static, str> {
        Cow::Borrowed("default")
    }

    /// Declare the event filters and handlers this reactor consumes.
    fn filters<S>(&self) -> Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>;
}

/// Handle one concrete event type.
pub trait React<E>: Reactor {
    /// React to one event.
    ///
    /// Reactions are at-least-once: a crash after the effect but before
    /// checkpoint persistence can redeliver the same event. Implementations
    /// must therefore be idempotent.
    ///
    /// [`EventContext::event_id`] is the same on every delivery. Use it to
    /// remember which events were handled, or as the idempotency key for the
    /// service you call. If one event can cause several calls, add the name of
    /// each action to its key.
    fn react(
        &self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &E,
    ) -> impl Future<Output = Result<(), Failure>> + Send;
}

/// Error returned by a reaction.
#[derive(Debug, thiserror::Error)]
pub enum Failure {
    /// Transient error; the runner retries according to its policy.
    #[error("retryable reaction error: {0}")]
    Retry(#[source] Box<dyn StdError + Send + Sync>),
    /// Fatal error; the runner stops.
    #[error("fatal reaction error: {0}")]
    Fatal(#[source] Box<dyn StdError + Send + Sync>),
}

impl Failure {
    /// Wrap a retryable infrastructure failure.
    pub fn retry(error: impl StdError + Send + Sync + 'static) -> Self {
        Self::Retry(Box::new(error))
    }

    /// Wrap a fatal infrastructure failure.
    pub fn fatal(error: impl StdError + Send + Sync + 'static) -> Self {
        Self::Fatal(Box::new(error))
    }

    fn into_inner(self) -> Box<dyn StdError + Send + Sync> {
        match self {
            Self::Retry(error) | Self::Fatal(error) => error,
        }
    }
}

/// The reason that a reactor couldn't be started.
///
/// `CheckpointError` is the error of the store passed to
/// [`with_checkpoints`](Builder::with_checkpoints). Without one, it is
/// [`Infallible`](std::convert::Infallible), so a `match` can leave out
/// [`Checkpoint`](Self::Checkpoint).
#[derive(Debug, thiserror::Error)]
pub enum StartError<StoreError, CheckpointError>
where
    StoreError: StdError + 'static,
    CheckpointError: StdError + 'static,
{
    /// The saved checkpoint could not be loaded.
    #[error("failed to load the checkpoint: {0}")]
    Checkpoint(#[source] CheckpointError),
    /// The event store returned an error.
    #[error("store error: {0}")]
    Store(#[source] StoreError),
}

/// The reason that a running reactor failed.
///
/// `CheckpointError` is as in [`StartError`].
#[derive(Debug, thiserror::Error)]
pub enum Error<StoreError, CheckpointError>
where
    StoreError: StdError + 'static,
    CheckpointError: StdError + 'static,
{
    /// Shared runner failure.
    #[error(transparent)]
    Runner(#[from] subscription::Error<StoreError>),
    /// Saving the checkpoint exhausted retries.
    #[error("failed to save the checkpoint: {0}")]
    Checkpoint(#[source] CheckpointError),
    /// A reaction returned a fatal error or exhausted retries.
    #[error("reaction failed: {0}")]
    Reaction(#[source] Box<dyn StdError + Send + Sync>),
}

/// Retry/backoff policy for [`Failure::Retry`], and for saving progress.
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    initial_delay: Duration,
    max_delay: Duration,
    max_retries: Option<usize>,
}

impl RetryPolicy {
    /// Create an exponential retry policy.
    #[must_use]
    pub const fn exponential(
        initial_delay: Duration,
        max_delay: Duration,
        max_retries: Option<usize>,
    ) -> Self {
        Self {
            initial_delay,
            max_delay,
            max_retries,
        }
    }

    /// Wait before another attempt, unless asked to stop. Returns `None` when
    /// there are no attempts left.
    async fn wait(
        &self,
        retry_index: &mut usize,
        stop_rx: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> Option<RunEventOutcome> {
        if self.max_retries.is_some_and(|max| *retry_index >= max) {
            return None;
        }
        let delay = self.next_delay(*retry_index);
        *retry_index += 1;
        tokio::select! {
            biased;
            _ = stop_rx => Some(RunEventOutcome::Stop),
            () = tokio::time::sleep(delay) => Some(RunEventOutcome::Processed),
        }
    }

    fn next_delay(&self, retry_index: usize) -> Duration {
        let shift = u32::try_from(retry_index).unwrap_or(u32::MAX);
        let multiplier = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_delay
            .saturating_mul(multiplier)
            .min(self.max_delay)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_millis(50),
            max_delay: Duration::from_secs(5),
            max_retries: None,
        }
    }
}

pub(crate) enum ReactDispatchError<StoreError>
where
    StoreError: StdError + 'static,
{
    EventDecode(event::DecodeError<StoreError>),
    Reaction(Failure),
}

type ReactHandler<R, S> = Box<
    dyn for<'a> Fn(
            &'a R,
            &'a event::Envelope<
                <S as event::Store>::Id,
                <S as event::Store>::Position,
                <S as event::Store>::Data,
                <S as event::Store>::Metadata,
            >,
            &'a S,
        ) -> Pin<
            Box<
                dyn Future<Output = Result<(), ReactDispatchError<<S as event::Store>::Error>>>
                    + Send
                    + 'a,
            >,
        > + Send
        + Sync,
>;

/// Combined filter configuration and async handlers for a reactor.
///
/// An event goes to the [`React<E>`] impl of every registered event type `E`
/// with a matching filter, once each. They run in registration order, and each
/// is retried on its own.
pub struct Filters<S, R>
where
    S: event::Store,
{
    pub(crate) routes: Routes<S, ReactHandler<R, S>>,
}

impl<S, R> Default for Filters<S, R>
where
    S: event::Store,
    R: Reactor<AggregateId = S::Id, Metadata = S::Metadata>,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<S, R> Filters<S, R>
where
    S: event::Store,
    R: Reactor<AggregateId = S::Id, Metadata = S::Metadata>,
{
    /// Create an empty filter set.
    #[must_use]
    pub fn new() -> Self {
        Self {
            routes: Routes::new(),
        }
    }

    fn push_domain_event<E>(&mut self, filter: event::Filter<S::Id, S::Position>)
    where
        E: DomainEvent + DeserializeOwned + Send + Sync + 'static,
        R: React<E>,
    {
        self.routes.add::<E>(
            [filter],
            Box::new(|reactor, stored, store| {
                Box::pin(async move {
                    let event: E = store.decode_event(stored).map_err(|error| {
                        ReactDispatchError::EventDecode(event::DecodeError::Store(error))
                    })?;
                    reactor
                        .react(EventContext::from_stored(stored), &event)
                        .await
                        .map_err(ReactDispatchError::Reaction)
                })
            }),
        );
    }

    fn push_projection_event<E>(
        &mut self,
        filters: impl IntoIterator<Item = event::Filter<S::Id, S::Position>>,
    ) where
        E: event::Decode + Send + Sync + 'static,
        R: React<E>,
    {
        self.routes.add::<E>(
            filters,
            Box::new(|reactor, stored, store| {
                Box::pin(async move {
                    let event =
                        E::from_stored(stored, store).map_err(ReactDispatchError::EventDecode)?;
                    reactor
                        .react(EventContext::from_stored(stored), &event)
                        .await
                        .map_err(ReactDispatchError::Reaction)
                })
            }),
        );
    }

    /// Subscribe to a specific event type globally.
    #[must_use]
    pub fn event<E>(mut self) -> Self
    where
        E: DomainEvent + DeserializeOwned + Send + Sync + 'static,
        R: React<E>,
    {
        self.push_domain_event::<E>(event::Filter::for_event(E::KIND));
        self
    }

    /// Subscribe to all event kinds supported by an [`event::Decode`] sum
    /// type.
    ///
    /// Other kinds of event are skipped, even from the same aggregates.
    #[must_use]
    pub fn events<E>(mut self) -> Self
    where
        E: event::Decode + Send + Sync + 'static,
        R: React<E>,
    {
        self.push_projection_event::<E>(
            E::KINDS.iter().map(|kind| event::Filter::for_event(*kind)),
        );
        self
    }

    /// Subscribe to a specific event type from a specific aggregate instance.
    ///
    /// The instance is named by the aggregate's own id type, projected onto the
    /// store's raw key via [`StorageKey`] — mirroring the command-side
    /// repository methods and the projection
    /// [`Filters`](crate::projection::Filters).
    #[must_use]
    pub fn event_for<A, E>(mut self, aggregate_id: &A::Id) -> Self
    where
        A: Aggregate,
        A::Id: StorageKey<S::Id>,
        E: DomainEvent + DeserializeOwned + Send + Sync + 'static,
        R: React<E>,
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
        A::Event: event::Decode + Send + Sync + 'static,
        R: React<A::Event>,
    {
        self.push_projection_event::<A::Event>([event::Filter::for_stream(
            A::KIND,
            aggregate_id.to_key(),
        )]);
        self
    }
}

/// Builder for configuring and starting a reactor.
pub struct Builder<S, R, CS>
where
    S: event::Store,
    R: Reactor,
{
    pub(crate) store: S,
    pub(crate) reactor: R,
    pub(crate) checkpoints: snapshot::Enabled<CS>,
    pub(crate) retry_policy: RetryPolicy,
}

impl<S, R, CS> Builder<S, R, CS>
where
    S: event::Store,
    R: Reactor,
{
    /// Create a builder. Called internally by
    /// [`Repository::react`](crate::repository::Repository::react).
    pub(crate) fn new(store: S, reactor: R, checkpoints: snapshot::Enabled<CS>) -> Self {
        Self {
            store,
            reactor,
            checkpoints,
            retry_policy: RetryPolicy::default(),
        }
    }

    /// Persist reactor progress to `store` when `policy` says so.
    ///
    /// After a crash, events since the last saved checkpoint are delivered
    /// again. [`Running::stop`] saves a checkpoint first, except with
    /// [`Policy::Never`](snapshot::Policy::Never).
    ///
    /// The checkpoint is kept when you change which events the reactor
    /// receives, as starting again would repeat every side effect. It therefore
    /// doesn't receive events of a newly listed kind from before the
    /// checkpoint. To handle those too, put the new kind in a reactor of its
    /// own.
    pub fn with_checkpoints<CS2>(self, store: CS2, policy: snapshot::Policy) -> Builder<S, R, CS2>
    where
        S: subscription::Store,
        CS2: snapshot::Store<String, Position = S::Checkpoint>,
    {
        Builder {
            store: self.store,
            reactor: self.reactor,
            checkpoints: snapshot::Enabled::new(store, policy),
            retry_policy: self.retry_policy,
        }
    }

    /// Configure retry/backoff for [`Failure::Retry`], and for saving
    /// progress. By default, retries never run out.
    #[must_use]
    pub const fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }
}

impl<S, R, CS> Builder<S, R, CS>
where
    S: subscription::Store + Clone + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    R: Reactor<AggregateId = S::Id, Metadata = S::Metadata> + Send + Sync + 'static,
    CS: snapshot::Store<String, Position = S::Checkpoint> + Send + Sync + 'static,
{
    /// Start the reactor in a background task.
    ///
    /// The reactor first handles the events committed since its checkpoint,
    /// then new ones as they are committed. This doesn't wait for it to handle
    /// any of them: call [`Running::caught_up`] for that.
    ///
    /// Dropping the returned handle stops the reactor.
    ///
    /// # Errors
    ///
    /// Returns a [`StartError`] if the checkpoint can't be loaded, or the store
    /// can't be read. Later failures are returned by [`Running::stop`].
    pub async fn start(
        self,
    ) -> Result<Running<S::Checkpoint, S::Error, CS::Error>, StartError<S::Error, CS::Error>> {
        let Self {
            store,
            reactor,
            checkpoints,
            retry_policy,
        } = self;

        let checkpoint_id = reactor.checkpoint_id().into_owned();
        let from_checkpoint = checkpoints
            .store
            .load::<()>(R::KIND, &checkpoint_id)
            .await
            .map_err(StartError::Checkpoint)?
            .map(|snapshot| snapshot.position);
        let (progress_tx, progress) = tokio::sync::watch::channel(from_checkpoint.clone());

        let routes = reactor.filters::<S>().routes;
        let event_filters = routes.event_filters();
        let catchup_target = store
            .latest_matching_checkpoint(&event_filters)
            .await
            .map_err(StartError::Store)?;

        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let strategy = ReactorStrategy {
            reactor,
            checkpoint_id,
            checkpoints,
            routes,
            retry_policy,
            events_since_checkpoint: 0,
        };
        let runner = EventRunner {
            strategy,
            progress_tx,
            last_checkpoint: from_checkpoint.clone(),
            observed: from_checkpoint.clone(),
        };
        let task = tokio::spawn(runner.run(store, event_filters, from_checkpoint, stop_rx));

        Ok(Running {
            progress,
            catchup_target,
            handle: SubscriptionHandle::new(stop_tx, task),
        })
    }
}

/// A running reactor, returned by [`Builder::start`].
///
/// Dropping this tells the reactor to stop, so keep it for as long as the
/// reactor should run. Call [`stop`](Self::stop) to also wait for it to finish,
/// and to find out whether it failed.
#[must_use = "dropping this stops the reactor"]
pub struct Running<Cp, StoreError, CheckpointError>
where
    StoreError: StdError + 'static,
    CheckpointError: StdError + 'static,
{
    progress: tokio::sync::watch::Receiver<Option<Cp>>,
    /// The last matching event when the reactor started, if there was one.
    catchup_target: Option<Cp>,
    handle: SubscriptionHandle<StoreError, Error<StoreError, CheckpointError>>,
}

impl<Cp, StoreError, CheckpointError> Running<Cp, StoreError, CheckpointError>
where
    StoreError: StdError + 'static,
    CheckpointError: StdError + 'static,
{
    /// Stop the reactor gracefully and wait for it to finish.
    ///
    /// If it has checkpoints, this saves its progress, even if the policy says
    /// that isn't due yet. The exception is
    /// [`Policy::Never`](snapshot::Policy::Never).
    ///
    /// # Errors
    ///
    /// Returns the reactor's error if it failed before being stopped, or
    /// [`Error::Checkpoint`] if its progress can't be saved. That isn't
    /// retried, so that stopping doesn't take long.
    pub async fn stop(self) -> Result<(), Error<StoreError, CheckpointError>>
    where
        Cp: Send + Sync,
        StoreError: Send,
        CheckpointError: Send,
    {
        self.handle.stop().await
    }

    /// Wait for the reactor to stop by itself, which means that it has
    /// failed.
    ///
    /// This never resolves while the reactor is healthy, so use it in
    /// `select!` with whatever else your application is waiting for. Then call
    /// [`stop`](Self::stop) to find out what went wrong.
    pub async fn stopped(&self)
    where
        Cp: Send + Sync,
        StoreError: Send,
        CheckpointError: Send,
    {
        // The task holds the sender, so this closes however the task ends.
        let mut progress = self.progress.clone();
        while progress.changed().await.is_ok() {}
    }

    /// Check if the reactor task is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.handle.is_running()
    }

    /// The latest checkpoint this reactor has processed.
    #[must_use]
    pub fn processed(&self) -> Option<Cp>
    where
        Cp: Clone,
    {
        self.progress.borrow().clone()
    }

    /// Wait until this reactor has handled every matching event that was
    /// committed before it started.
    ///
    /// Returns straight away if it already has, even if it has stopped since.
    /// For events committed after it started, use
    /// [`wait_for`](Self::wait_for).
    ///
    /// By default, a reaction is retried until it succeeds, so an event that
    /// keeps failing makes this wait for ever. If your application can start
    /// without the reactor being up to date, put a timeout around this call.
    /// The reactor carries on, and you can call this again.
    ///
    /// # Errors
    ///
    /// Returns [`subscription::WaitError::Stopped`] if the reactor fails first.
    /// Call [`stop`](Self::stop) to find out why.
    pub async fn caught_up(&self) -> Result<(), subscription::WaitError>
    where
        Cp: PartialOrd + Send + Sync,
        StoreError: Send,
        CheckpointError: Send,
    {
        wait_until_processed(&self.progress, self.catchup_target.as_ref()).await
    }

    /// Wait until this reactor has processed at least up to `token`.
    ///
    /// # Errors
    ///
    /// Returns [`subscription::WaitError::Stopped`] if the runtime
    /// stops before reaching `token`.
    pub async fn wait_for(&self, token: ConsistencyToken<Cp>) -> Result<(), subscription::WaitError>
    where
        Cp: PartialOrd + Send + Sync,
        StoreError: Send,
        CheckpointError: Send,
    {
        wait_until_processed(&self.progress, Some(token.checkpoint())).await
    }
}

struct ReactorStrategy<S, R, CS>
where
    S: event::Store,
    R: Reactor<AggregateId = S::Id, Metadata = S::Metadata>,
{
    reactor: R,
    checkpoint_id: String,
    checkpoints: snapshot::Enabled<CS>,
    routes: Routes<S, ReactHandler<R, S>>,
    retry_policy: RetryPolicy,
    events_since_checkpoint: u64,
}

impl<S, R, CS> ReactorStrategy<S, R, CS>
where
    S: subscription::Store,
    R: Reactor<AggregateId = S::Id, Metadata = S::Metadata>,
    CS: snapshot::Store<String, Position = S::Checkpoint>,
{
    /// Save the checkpoint if `policy` says so.
    async fn save_checkpoint(
        &mut self,
        policy: snapshot::Policy,
        checkpoint: &S::Checkpoint,
    ) -> Result<(), CS::Error> {
        if policy.is_due(self.events_since_checkpoint) {
            let snapshot = Snapshot {
                position: checkpoint.clone(),
                data: (),
            };
            self.checkpoints
                .store
                .save(R::KIND, &self.checkpoint_id, snapshot)
                .await?;
            self.events_since_checkpoint = 0;
        }
        Ok(())
    }
}

// The strategy futures must be `Send` (the runner spawns them), which an
// `async fn` return cannot express; the explicit `-> impl Future + Send` is
// required, so `manual_async_fn` does not apply here.
#[allow(clippy::manual_async_fn)]
impl<S, R, CS> RunStrategy<S> for ReactorStrategy<S, R, CS>
where
    S: subscription::Store + Send + Sync + 'static,
    S::Data: Send,
    S::Metadata: Send + Sync,
    R: Reactor<AggregateId = S::Id, Metadata = S::Metadata> + Send + Sync + 'static,
    CS: snapshot::Store<String, Position = S::Checkpoint> + Send + Sync + 'static,
{
    type Error = Error<S::Error, CS::Error>;

    fn on_event<'a>(
        &'a mut self,
        _checkpoint: &'a S::Checkpoint,
        event: &'a event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &'a S,
        stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a {
        async move {
            for handler in self.routes.handlers_for(event) {
                let mut retry_index = 0;
                loop {
                    match handler(&self.reactor, event, store).await {
                        Ok(()) => break,
                        Err(ReactDispatchError::EventDecode(error)) => {
                            return Err(subscription::Error::EventDecode(error).into());
                        }
                        Err(ReactDispatchError::Reaction(Failure::Fatal(error))) => {
                            return Err(Error::Reaction(error));
                        }
                        Err(ReactDispatchError::Reaction(error @ Failure::Retry(_))) => {
                            // By default this goes on for ever, holding up
                            // later events, and nothing else would show it.
                            tracing::warn!(
                                %error,
                                kind = R::KIND,
                                event_id = %event.id,
                                attempt = retry_index + 1,
                                "reaction failed"
                            );
                            match self.retry_policy.wait(&mut retry_index, stop_rx).await {
                                Some(RunEventOutcome::Processed) => {}
                                Some(RunEventOutcome::Stop) => return Ok(RunEventOutcome::Stop),
                                None => return Err(Error::Reaction(error.into_inner())),
                            }
                        }
                    }
                }
            }
            self.events_since_checkpoint += 1;
            Ok(RunEventOutcome::Processed)
        }
    }

    /// Retries, rather than carrying on without saving, because a restart would
    /// then repeat more reactions than the snapshot policy allows for.
    fn save_if_due<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
        stop_rx: &'a mut tokio::sync::oneshot::Receiver<()>,
    ) -> impl Future<Output = Result<RunEventOutcome, Self::Error>> + Send + 'a {
        async move {
            let mut retry_index = 0;
            while let Err(error) = self
                .save_checkpoint(self.checkpoints.policy, checkpoint)
                .await
            {
                tracing::warn!(%error, "failed to save reactor progress");
                match self.retry_policy.wait(&mut retry_index, stop_rx).await {
                    Some(RunEventOutcome::Processed) => {}
                    Some(RunEventOutcome::Stop) => return Ok(RunEventOutcome::Stop),
                    None => return Err(Error::Checkpoint(error)),
                }
            }
            Ok(RunEventOutcome::Processed)
        }
    }

    fn save_on_stop<'a>(
        &'a mut self,
        checkpoint: &'a S::Checkpoint,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a {
        async move {
            self.save_checkpoint(self.checkpoints.policy.on_stop(), checkpoint)
                .await
                .map_err(Error::Checkpoint)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io, time::Duration};

    use super::*;
    use crate::subscription;

    // --- RetryPolicy ---

    #[test]
    fn retry_policy_delay_starts_at_initial() {
        let policy =
            RetryPolicy::exponential(Duration::from_millis(10), Duration::from_secs(1), None);
        assert_eq!(policy.next_delay(0), Duration::from_millis(10));
    }

    #[test]
    fn retry_policy_delay_doubles_each_step() {
        let policy =
            RetryPolicy::exponential(Duration::from_millis(10), Duration::from_secs(1), None);
        assert_eq!(policy.next_delay(1), Duration::from_millis(20));
        assert_eq!(policy.next_delay(2), Duration::from_millis(40));
        assert_eq!(policy.next_delay(3), Duration::from_millis(80));
    }

    #[test]
    fn retry_policy_delay_saturates_at_max() {
        let policy =
            RetryPolicy::exponential(Duration::from_millis(10), Duration::from_millis(50), None);
        // 10ms * 8 = 80ms > 50ms cap
        assert_eq!(policy.next_delay(3), Duration::from_millis(50));
        assert_eq!(policy.next_delay(100), Duration::from_millis(50));
    }

    #[test]
    fn retry_policy_large_index_no_overflow() {
        let policy =
            RetryPolicy::exponential(Duration::from_millis(10), Duration::from_secs(5), None);
        // Both very large indices should saturate silently rather than
        // panicking.
        let _ = policy.next_delay(64);
        let _ = policy.next_delay(usize::MAX);
    }

    #[test]
    fn retry_policy_default_has_sane_bounds() {
        let policy = RetryPolicy::default();
        // First retry should be short; after many retries it must cap.
        assert!(policy.next_delay(0) < Duration::from_secs(1));
        assert_eq!(policy.next_delay(usize::MAX), policy.max_delay);
    }

    // --- Failure ---

    #[test]
    fn react_error_retry_display_mentions_retryable() {
        let err = Failure::retry(io::Error::other("transient failure"));
        assert!(err.to_string().contains("retryable"));
        assert!(err.source().is_some());
    }

    #[test]
    fn react_error_fatal_display_mentions_fatal() {
        let err = Failure::fatal(io::Error::other("permanent failure"));
        assert!(err.to_string().contains("fatal"));
        assert!(err.source().is_some());
    }

    // --- Error ---

    #[test]
    fn reactor_error_checkpoint_has_source() {
        let err: Error<io::Error, io::Error> =
            Error::Checkpoint(io::Error::other("db unavailable"));
        assert!(err.to_string().contains("checkpoint"));
        assert!(err.source().is_some());
    }

    #[test]
    fn reactor_error_reaction_has_source() {
        let err: Error<io::Error, io::Error> =
            Error::Reaction(Box::new(io::Error::other("side-effect failed")));
        assert!(err.to_string().contains("reaction failed"));
        assert!(err.source().is_some());
    }

    #[test]
    fn reactor_error_runner_displays_transparently() {
        let inner: subscription::Error<io::Error> = subscription::Error::TaskPanicked;
        let err: Error<io::Error, io::Error> = Error::Runner(inner);
        assert!(err.to_string().contains("panicked"));
    }
}
