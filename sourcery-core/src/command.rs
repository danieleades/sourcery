//! The builder returned by [`Repository`]'s `create`, `update` and `upsert`.
//!
//! Set any options, then pass the command to [`execute`](Builder::execute):
//!
//! ```ignore
//! let token = repo
//!     .update::<Account>(&id, &metadata)
//!     .retry_conflicts(3)
//!     .tracked()
//!     .execute(&Deposit { amount: 100 })
//!     .await?;
//! ```

use std::{future::Future, marker::PhantomData};

use serde::Serialize;

use crate::{
    aggregate::{Aggregate, Handle, HandleCreate},
    event::{EventKind, ProjectionEvent},
    key::StorageKey,
    repository::{AggregateSnapshots, CommandError, LifecycleError, Repository},
    store::EventStore,
    subscription::{ConsistencyToken, SubscribableStore},
};

type CommandResult<T, E, S> =
    Result<T, CommandError<E, <S as EventStore>::Position, <S as EventStore>::Error>>;

/// The command must start a new stream.
pub struct Create;

/// The command needs an existing stream.
pub struct Update;

/// The command accepts a new or an existing stream.
pub struct Upsert;

/// Modes that load the aggregate first, so another writer can get in between.
#[doc(hidden)]
pub trait Retry {}
impl Retry for Update {}
impl Retry for Upsert {}

/// A command that aggregate `A` handles in the given mode.
///
/// Implemented for you: implement [`Handle`] or [`HandleCreate`] instead.
#[diagnostic::on_unimplemented(
    message = "`{A}` doesn't handle the command `{Self}`",
    note = "`create` needs `HandleCreate`, `update` needs `Handle`, and `upsert` needs both"
)]
pub trait CommandFor<A: Aggregate, Mode>: Sync {
    /// The handler's error.
    type Error;

    /// Execute the command once. Returns the commit's checkpoint, or `None` if
    /// the command produced no events.
    #[doc(hidden)]
    fn execute<S, M>(
        &self,
        repository: &Repository<S, M>,
        id: &S::Id,
        metadata: &S::Metadata,
    ) -> impl Future<Output = CommandResult<Option<S::Checkpoint>, Self::Error, S>> + Send
    where
        S: EventStore,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync;
}

// If there are two handlers, their errors must be the same type, as either
// could run.
macro_rules! command_for {
    ($mode:ty, $method:ident, $handler:ident $($also:ident)?, $($event:ident)+, $($creation:ident)*) => {
        impl<A, C: Sync> CommandFor<A, $mode> for C
        where
            A: Aggregate + $handler<C> $(+ $also<C, Error = <A as $handler<C>>::Error>)? + Send,
            A::CreationEvent: $($creation)*,
            A::Event: $($event +)+ Send + Sync,
        {
            type Error = <A as $handler<C>>::Error;

            async fn execute<S, M>(
                &self,
                repository: &Repository<S, M>,
                id: &S::Id,
                metadata: &S::Metadata,
            ) -> CommandResult<Option<S::Checkpoint>, Self::Error, S>
            where
                S: EventStore,
                S::Metadata: Clone,
                M: AggregateSnapshots<S, A> + Sync,
            {
                repository.$method::<A, C>(id, self, metadata).await
            }
        }
    };
}
command_for!(Create, create_committed, HandleCreate, EventKind Serialize,);
command_for!(Update, update_committed, Handle, EventKind Serialize ProjectionEvent, ProjectionEvent);
command_for!(Upsert, upsert_committed, Handle HandleCreate, EventKind Serialize ProjectionEvent, ProjectionEvent);

/// What executing a command returns: `()`, or a token once
/// [`tracked`](Builder::tracked).
#[doc(hidden)]
pub trait CommandOutput<Checkpoint> {
    fn from_checkpoint(checkpoint: Option<Checkpoint>) -> Self;
}

impl<Checkpoint> CommandOutput<Checkpoint> for () {
    fn from_checkpoint(_: Option<Checkpoint>) {}
}

impl<Checkpoint> CommandOutput<Checkpoint> for Option<ConsistencyToken<Checkpoint>> {
    fn from_checkpoint(checkpoint: Option<Checkpoint>) -> Self {
        checkpoint.map(ConsistencyToken::new)
    }
}

/// Options for a command that hasn't been executed yet.
#[must_use = "nothing happens until you call `execute`"]
pub struct Builder<'a, S: EventStore, M, A: Aggregate, Mode, Output = ()> {
    repository: &'a Repository<S, M>,
    id: &'a A::Id,
    metadata: &'a S::Metadata,
    max_retries: usize,
    types: PhantomData<fn(Mode) -> Output>,
}

impl<'a, S: EventStore, M, A: Aggregate, Mode> Builder<'a, S, M, A, Mode> {
    pub(crate) const fn new(
        repository: &'a Repository<S, M>,
        id: &'a A::Id,
        metadata: &'a S::Metadata,
    ) -> Self {
        Self {
            repository,
            id,
            metadata,
            max_retries: 0,
            types: PhantomData,
        }
    }

    /// Return a [`ConsistencyToken`] for the command's events.
    ///
    /// Pass it to
    /// [`Subscription::wait_for`](crate::subscription::Subscription::wait_for)
    /// to be sure that a live read model includes them. The token is `None` if
    /// the command produced no events.
    pub const fn tracked(
        self,
    ) -> Builder<'a, S, M, A, Mode, Option<ConsistencyToken<S::Checkpoint>>>
    where
        S: SubscribableStore,
    {
        Builder {
            repository: self.repository,
            id: self.id,
            metadata: self.metadata,
            max_retries: self.max_retries,
            types: PhantomData,
        }
    }
}

impl<S: EventStore, M, A: Aggregate, Mode: Retry, Output> Builder<'_, S, M, A, Mode, Output> {
    /// If another writer changes the stream first, reload the aggregate and
    /// execute the command again, up to `max_retries` times.
    pub const fn retry_conflicts(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }
}

impl<S, M, A, Mode, Output> Builder<'_, S, M, A, Mode, Output>
where
    S: EventStore,
    S::Metadata: Clone,
    M: AggregateSnapshots<S, A> + Sync,
    A: Aggregate,
    A::Id: StorageKey<S::Id>,
    Output: CommandOutput<S::Checkpoint>,
{
    /// Execute the command.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] if the command fails. Nothing has been saved
    /// unless the error is [`CommandError::Store`], when it may have been.
    pub fn execute<C: CommandFor<A, Mode>>(
        self,
        command: &C,
    ) -> impl Future<Output = CommandResult<Output, C::Error, S>> + Send {
        let Self {
            repository,
            id,
            metadata,
            max_retries,
            ..
        } = self;
        let id = id.to_key();
        async move {
            let mut retries = 0;
            loop {
                match command.execute(repository, &id, metadata).await {
                    Ok(checkpoint) => return Ok(Output::from_checkpoint(checkpoint)),
                    // An upsert reports the second when another writer creates
                    // the stream first.
                    Err(
                        CommandError::Concurrency(_)
                        | CommandError::Lifecycle(LifecycleError::AggregateAlreadyExists),
                    ) if retries < max_retries => retries += 1,
                    Err(error) => return Err(error),
                }
            }
        }
    }
}
