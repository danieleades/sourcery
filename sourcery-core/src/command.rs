//! The builder returned by [`Repository`]'s `create`, `update` and `upsert`.
//!
//! Set any options, then call [`execute`](Command::execute):
//!
//! ```ignore
//! let token = repo
//!     .update::<Account>(&id, &Deposit { amount: 100 }, &metadata)
//!     .retry_conflicts(3)
//!     .tracked()
//!     .execute()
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

type CommandResult<T, A, S> = Result<
    T,
    CommandError<<A as Aggregate>::Error, <S as EventStore>::Position, <S as EventStore>::Error>,
>;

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
    /// Execute the command once. Returns the commit's checkpoint, or `None` if
    /// the command produced no events.
    #[doc(hidden)]
    fn execute<S, M>(
        &self,
        repository: &Repository<S, M>,
        id: &S::Id,
        metadata: &S::Metadata,
    ) -> impl Future<Output = CommandResult<Option<S::Checkpoint>, A, S>> + Send
    where
        S: EventStore,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync;
}

macro_rules! command_for {
    ($mode:ty, $method:ident, $($handler:ident)+, $($event:ident)+, $($creation:ident)*) => {
        impl<A, C: Sync> CommandFor<A, $mode> for C
        where
            A: Aggregate + $($handler<C> +)+ Send,
            A::CreationEvent: $($creation)*,
            A::Event: $($event +)+ Send + Sync,
        {
            async fn execute<S, M>(
                &self,
                repository: &Repository<S, M>,
                id: &S::Id,
                metadata: &S::Metadata,
            ) -> CommandResult<Option<S::Checkpoint>, A, S>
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
/// [`tracked`](Command::tracked).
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

/// A command that is ready to [`execute`](Self::execute).
#[allow(clippy::struct_field_names)]
#[must_use = "a command does nothing until you call `execute`"]
pub struct Command<'a, S: EventStore, M, A: Aggregate, C, Mode, Output = ()> {
    repository: &'a Repository<S, M>,
    id: &'a A::Id,
    command: &'a C,
    metadata: &'a S::Metadata,
    max_retries: usize,
    types: PhantomData<fn(Mode) -> Output>,
}

impl<'a, S: EventStore, M, A: Aggregate, C, Mode> Command<'a, S, M, A, C, Mode> {
    pub(crate) const fn new(
        repository: &'a Repository<S, M>,
        id: &'a A::Id,
        command: &'a C,
        metadata: &'a S::Metadata,
    ) -> Self {
        Self {
            repository,
            id,
            command,
            metadata,
            max_retries: 0,
            types: PhantomData,
        }
    }

    /// Return a [`ConsistencyToken`] for this command's events.
    ///
    /// Pass it to
    /// [`Subscription::wait_for`](crate::subscription::Subscription::wait_for)
    /// to be sure that a live read model includes them. The token is `None` if
    /// the command produced no events.
    pub const fn tracked(
        self,
    ) -> Command<'a, S, M, A, C, Mode, Option<ConsistencyToken<S::Checkpoint>>>
    where
        S: SubscribableStore,
    {
        Command {
            repository: self.repository,
            id: self.id,
            command: self.command,
            metadata: self.metadata,
            max_retries: self.max_retries,
            types: PhantomData,
        }
    }
}

impl<S: EventStore, M, A: Aggregate, C, Mode: Retry, Output> Command<'_, S, M, A, C, Mode, Output> {
    /// If another writer changes the stream first, reload the aggregate and
    /// execute the command again, up to `max_retries` times.
    pub const fn retry_conflicts(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }
}

impl<'a, S, M, A, C, Mode, Output> Command<'a, S, M, A, C, Mode, Output>
where
    S: EventStore,
    S::Metadata: Clone,
    M: AggregateSnapshots<S, A> + Sync,
    A: Aggregate,
    A::Id: StorageKey<S::Id>,
    C: CommandFor<A, Mode>,
    Output: CommandOutput<S::Checkpoint>,
{
    /// Execute the command.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError`] if the command fails. Nothing has been saved
    /// unless the error is [`CommandError::Store`], when it may have been.
    #[allow(clippy::type_complexity)]
    pub fn execute(
        self,
    ) -> impl Future<Output = CommandResult<Output, A, S>> + Send + use<'a, S, M, A, C, Mode, Output>
    {
        let Self {
            repository,
            id,
            command,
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
