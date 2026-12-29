//! The builder returned by [`Repository`]'s `create`, `update` and `upsert`.

use std::{future::Future, marker::PhantomData};

use serde::Serialize;

use crate::{
    aggregate::{Aggregate, Handle, HandleCreate},
    event::{self, Decode, Kind},
    key::StorageKey,
    projection,
    repository::{AggregateSnapshots, Repository},
    subscription::{self, ConsistencyToken},
};

type CommandResult<T, E, S> =
    Result<T, Error<E, <S as event::Store>::Position, <S as event::Store>::Error>>;

/// Error type for command execution.
///
/// Implements [`std::error::Error`] if `AggregateError` does.
#[derive(Debug, thiserror::Error)]
pub enum Error<AggregateError, Position, StoreError>
where
    Position: std::fmt::Debug + 'static,
    StoreError: std::error::Error + 'static,
{
    /// The aggregate returned an error, so nothing was saved.
    #[error("aggregate rejected command: {0}")]
    Rejected(#[source] AggregateError),
    /// Returned by [`Repository::update`] when the stream has no events.
    #[error("aggregate not found")]
    NotFound,
    /// Returned by [`Repository::create`] when the stream already has events.
    #[error("aggregate already exists")]
    AlreadyExists,
    /// Another writer appended to the stream after it was loaded.
    #[error(transparent)]
    Conflict(event::ConcurrencyConflict<Position>),
    /// The aggregate's existing events couldn't be read back.
    #[error("failed to rebuild aggregate state: {0}")]
    Load(#[source] projection::Error<StoreError>),
    /// The new events couldn't be saved.
    #[error("failed to persist events: {0}")]
    Store(#[source] StoreError),
}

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
        S: event::Store,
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
                S: event::Store,
                S::Metadata: Clone,
                M: AggregateSnapshots<S, A> + Sync,
            {
                repository.$method::<A, C>(id, self, metadata).await
            }
        }
    };
}
command_for!(Create, create_committed, HandleCreate, Kind Serialize,);
command_for!(Update, update_committed, Handle, Kind Serialize Decode, Decode);
command_for!(Upsert, upsert_committed, Handle HandleCreate, Kind Serialize Decode, Decode);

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
pub struct Builder<'a, S: event::Store, M, A: Aggregate, Mode, Output = ()> {
    repository: &'a Repository<S, M>,
    id: &'a A::Id,
    metadata: &'a S::Metadata,
    max_retries: usize,
    types: PhantomData<fn(Mode) -> Output>,
}

impl<'a, S: event::Store, M, A: Aggregate, Mode> Builder<'a, S, M, A, Mode> {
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
        S: subscription::Store,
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

impl<S: event::Store, M, A: Aggregate, Mode: Retry, Output> Builder<'_, S, M, A, Mode, Output> {
    /// If another writer changes the stream first, reload the aggregate and
    /// execute the command again, up to `max_retries` times.
    pub const fn retry_conflicts(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }
}

impl<S, M, A, Mode, Output> Builder<'_, S, M, A, Mode, Output>
where
    S: event::Store,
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
    /// Returns [`Error`] if the command fails. Nothing has been saved
    /// unless the error is [`Error::Store`], when it may have been.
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
                    Err(Error::Conflict(_) | Error::AlreadyExists) if retries < max_retries => {
                        retries += 1;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
}
