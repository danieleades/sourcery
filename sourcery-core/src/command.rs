//! The builder returned by [`Repository`]'s `create`, `update` and `upsert`.

use std::{future::Future, marker::PhantomData};

use serde::Serialize;

use crate::{
    aggregate::{Aggregate, Handle, HandleCreate},
    event::{self, Decode, Kind},
    key::StorageKey,
    projection,
    repository::{AggregateSnapshots, Change, Repository, private},
    subscription::{self, ConsistencyToken},
};

/// What a command returns in the given mode, where `E` is the handler's error.
type CommandResult<T, E, S, Mode> = Result<
    T,
    <Mode as Operation>::Error<E, <S as event::Store>::Position, <S as event::Store>::Error>,
>;

/// Why [`Repository::create`] failed.
///
/// Implements [`std::error::Error`] if `AggregateError` does.
#[derive(Debug, thiserror::Error)]
pub enum CreateError<AggregateError, StoreError>
where
    StoreError: std::error::Error + 'static,
{
    /// The aggregate returned an error, so nothing was saved.
    #[error("aggregate rejected command: {0}")]
    Rejected(#[source] AggregateError),
    /// The stream already has events. Trying again can't help.
    #[error("aggregate already exists")]
    AlreadyExists,
    /// The new events couldn't be saved.
    #[error("failed to persist events: {0}")]
    Store(#[source] StoreError),
}

/// Why [`Repository::update`] failed.
///
/// Implements [`std::error::Error`] if `AggregateError` does.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError<AggregateError, Position, StoreError>
where
    Position: std::fmt::Debug + 'static,
    StoreError: std::error::Error + 'static,
{
    /// The aggregate returned an error, so nothing was saved.
    #[error("aggregate rejected command: {0}")]
    Rejected(#[source] AggregateError),
    /// The stream has no events.
    #[error("aggregate not found")]
    NotFound,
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

/// Why [`Repository::upsert`] failed.
///
/// Implements [`std::error::Error`] if `AggregateError` does.
#[derive(Debug, thiserror::Error)]
pub enum UpsertError<AggregateError, Position, StoreError>
where
    Position: std::fmt::Debug + 'static,
    StoreError: std::error::Error + 'static,
{
    /// The aggregate returned an error, so nothing was saved.
    #[error("aggregate rejected command: {0}")]
    Rejected(#[source] AggregateError),
    /// Another writer created or appended to the stream after it was loaded.
    #[error(transparent)]
    Conflict(event::ConcurrencyConflict<Position>),
    /// The aggregate's existing events couldn't be read back.
    #[error("failed to rebuild aggregate state: {0}")]
    Load(#[source] projection::Error<StoreError>),
    /// The new events couldn't be saved.
    #[error("failed to persist events: {0}")]
    Store(#[source] StoreError),
}

impl<E, StoreError: std::error::Error + 'static> CreateError<E, StoreError> {
    /// The commit expected a new stream, so a conflict means that there already
    /// is one.
    fn from_commit<Position: std::fmt::Debug>(
        error: event::OptimisticCommitError<Position, StoreError>,
    ) -> Self {
        match error {
            event::OptimisticCommitError::Conflict(_) => Self::AlreadyExists,
            event::OptimisticCommitError::Store(error)
            | event::OptimisticCommitError::Serialization { source: error, .. } => {
                Self::Store(error)
            }
        }
    }
}

/// The command must start a new stream.
pub struct Create;

/// The command needs an existing stream.
pub struct Update;

/// The command accepts a new or an existing stream.
pub struct Upsert;

/// What a command does to the stream: [`Create`], [`Update`] or [`Upsert`].
///
/// It decides which error the command fails with.
pub trait Operation: private::Sealed {
    /// [`CreateError`], [`UpdateError`] or [`UpsertError`].
    type Error<
        AggregateError,
        Position: std::fmt::Debug + 'static,
        StoreError: std::error::Error + 'static,
    >: MaybeConflict;
}

macro_rules! operation {
    ($mode:ty, $error:ty) => {
        impl private::Sealed for $mode {}
        impl Operation for $mode {
            type Error<
                E,
                Position: std::fmt::Debug + 'static,
                StoreError: std::error::Error + 'static,
            > = $error;
        }
    };
}
operation!(Create, CreateError<E, StoreError>);
operation!(Update, UpdateError<E, Position, StoreError>);
operation!(Upsert, UpsertError<E, Position, StoreError>);

/// An error that running the command again might avoid.
#[doc(hidden)]
pub trait MaybeConflict {
    fn is_conflict(&self) -> bool;
}

impl<E, StoreError: std::error::Error + 'static> MaybeConflict for CreateError<E, StoreError> {
    fn is_conflict(&self) -> bool {
        false
    }
}

macro_rules! conflicting_error {
    ($error:ident) => {
        impl<E, Position, StoreError> $error<E, Position, StoreError>
        where
            Position: std::fmt::Debug + 'static,
            StoreError: std::error::Error + 'static,
        {
            fn from_commit(error: event::OptimisticCommitError<Position, StoreError>) -> Self {
                match error {
                    event::OptimisticCommitError::Conflict(conflict) => Self::Conflict(conflict),
                    event::OptimisticCommitError::Store(error)
                    | event::OptimisticCommitError::Serialization { source: error, .. } => {
                        Self::Store(error)
                    }
                }
            }
        }

        impl<E, Position, StoreError> MaybeConflict for $error<E, Position, StoreError>
        where
            Position: std::fmt::Debug + 'static,
            StoreError: std::error::Error + 'static,
        {
            fn is_conflict(&self) -> bool {
                matches!(self, Self::Conflict(_))
            }
        }
    };
}
conflicting_error!(UpdateError);
conflicting_error!(UpsertError);

/// Operations that load the aggregate first, so another writer can get in
/// between.
#[doc(hidden)]
pub trait Retry: Operation {}
impl Retry for Update {}
impl Retry for Upsert {}

/// A command that aggregate `A` handles in the given mode.
///
/// Implemented for you: implement [`Handle`] or [`HandleCreate`] instead.
#[diagnostic::on_unimplemented(
    message = "`{A}` doesn't handle the command `{Self}`",
    note = "`create` needs `HandleCreate`, `update` needs `Handle`, and `upsert` needs both"
)]
pub trait CommandFor<A: Aggregate, Mode: Operation>: Sync {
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
    ) -> impl Future<Output = CommandResult<Option<S::Checkpoint>, Self::Error, S, Mode>> + Send
    where
        S: event::Store,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync;
}

impl<A, C: Sync> CommandFor<A, Create> for C
where
    A: Aggregate + HandleCreate<C> + Send,
    A::Event: Kind + Serialize + Send + Sync,
{
    type Error = A::Error;

    async fn execute<S, M>(
        &self,
        repository: &Repository<S, M>,
        id: &S::Id,
        metadata: &S::Metadata,
    ) -> CommandResult<Option<S::Checkpoint>, Self::Error, S, Create>
    where
        S: event::Store,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let created = A::handle_create(self).map_err(CreateError::Rejected)?;

        // No need to check first: the commit expects a new stream, so it
        // conflicts if there already is one.
        repository
            .commit(id, Change::Create(created), metadata)
            .await
            .map_err(CreateError::from_commit)
    }
}

impl<A, C: Sync> CommandFor<A, Update> for C
where
    A: Aggregate + Handle<C> + Send,
    A::CreationEvent: Decode,
    A::UpdateEvent: Decode,
    A::Event: Kind + Serialize + Send + Sync,
{
    type Error = A::Error;

    async fn execute<S, M>(
        &self,
        repository: &Repository<S, M>,
        id: &S::Id,
        metadata: &S::Metadata,
    ) -> CommandResult<Option<S::Checkpoint>, Self::Error, S, Update>
    where
        S: event::Store,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let loaded = repository
            .load_aggregate::<A>(id)
            .await
            .map_err(UpdateError::Load)?
            .ok_or(UpdateError::NotFound)?;
        let events = loaded
            .aggregate
            .handle(self)
            .map_err(UpdateError::Rejected)?;

        repository
            .commit(id, Change::Update(loaded, events), metadata)
            .await
            .map_err(UpdateError::from_commit)
    }
}

// Either handler could run, so their errors must be the same type.
impl<A, C: Sync> CommandFor<A, Upsert> for C
where
    A: Aggregate + Handle<C> + HandleCreate<C, Error = <A as Handle<C>>::Error> + Send,
    A::CreationEvent: Decode,
    A::UpdateEvent: Decode,
    A::Event: Kind + Serialize + Send + Sync,
{
    type Error = <A as Handle<C>>::Error;

    async fn execute<S, M>(
        &self,
        repository: &Repository<S, M>,
        id: &S::Id,
        metadata: &S::Metadata,
    ) -> CommandResult<Option<S::Checkpoint>, Self::Error, S, Upsert>
    where
        S: event::Store,
        S::Metadata: Clone,
        M: AggregateSnapshots<S, A> + Sync,
    {
        let loaded = repository
            .load_aggregate::<A>(id)
            .await
            .map_err(UpsertError::Load)?;
        let change = match loaded {
            Some(loaded) => loaded
                .aggregate
                .handle(self)
                .map(|events| Change::Update(loaded, events)),
            None => A::handle_create(self).map(Change::Create),
        }
        .map_err(UpsertError::Rejected)?;

        repository
            .commit(id, change, metadata)
            .await
            .map_err(UpsertError::from_commit)
    }
}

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
    /// [`Running::wait_for`](crate::subscription::Running::wait_for)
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
    /// If another writer creates or changes the stream first, reload the
    /// aggregate and execute the command again, up to `max_retries` times.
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
    Mode: Operation,
    Output: CommandOutput<S::Checkpoint>,
{
    /// Execute the command.
    ///
    /// # Errors
    ///
    /// Returns [`CreateError`], [`UpdateError`] or [`UpsertError`], depending
    /// on the operation. Nothing has been saved unless the error is `Store`,
    /// when it may have been.
    pub fn execute<C: CommandFor<A, Mode>>(
        self,
        command: &C,
    ) -> impl Future<Output = CommandResult<Output, C::Error, S, Mode>> + Send {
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
                    Err(error) if retries < max_retries && error.is_conflict() => {
                        retries += 1;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
}
