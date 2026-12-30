//! Command-side domain primitives.
//!
//! This module defines the building blocks for aggregates: state reconstruction
//! (`Apply`) and command handling (`Handle` / `HandleCreate`). The
//! `#[derive(Aggregate)]` macro lives here to keep domain ergonomics in one
//! spot.

/// Command-side entities that produce domain events.
///
/// Aggregates rebuild their state from events (`Apply<E>`) and validate
/// commands via [`Handle<C>`] and [`HandleCreate<C>`]. The derive macro
/// generates the event enum and plumbing automatically, while keeping your
/// state struct focused on domain behaviour.
///
/// Aggregates are domain objects and do not require serialisation by default.
///
/// If you enable snapshots (via `Repository::with_snapshots`), the aggregate
/// state must be serialisable (`Serialize + DeserializeOwned`).
// ANCHOR: aggregate_trait
pub trait Aggregate {
    /// Aggregate type identifier used by the event store.
    ///
    /// This is combined with the aggregate ID to create stream identifiers. So
    /// it must never change, or the existing streams can't be found any more.
    ///
    /// Use lowercase, kebab-case for consistency: `"product"`,
    /// `"user-account"`, etc.
    const KIND: &'static str;

    /// Any event in this aggregate's streams.
    ///
    /// Generated automatically by `#[derive(Aggregate)]` as `{Struct}Event`.
    type Event;

    /// The aggregate instance identifier type.
    ///
    /// Must match the `event::Store::Id` type used in the same repository.
    type Id;

    /// The events that can start a stream.
    ///
    /// `#[derive(Aggregate)]` generates `{Struct}CreationEvent` from the types
    /// in `create(...)`. Without `create(...)`, any event can start a stream,
    /// and this is the same type as [`Event`](Self::Event).
    type CreationEvent: Into<Self::Event>;

    /// The events that can come later in a stream.
    ///
    /// `#[derive(Aggregate)]` generates `{Struct}UpdateEvent` from the types in
    /// `events(...)`. Without `create(...)`, this is the same type as
    /// [`Event`](Self::Event).
    type UpdateEvent: Into<Self::Event>;

    /// Construct aggregate state from its very first event.
    ///
    /// Called when a stream is created, and when loading one that has no
    /// snapshot. The first event is passed to `create` rather than `apply`,
    /// allowing aggregates to initialise required fields without needing
    /// `Default`.
    ///
    /// When using `#[derive(Aggregate)]` with a `create(EventType)` attribute,
    /// this dispatches to your [`Create<E>`] implementation. Without the
    /// `create(...)` attribute it falls back to `Default::default()` + `apply`.
    fn from_first_event(event: &Self::CreationEvent) -> Self;

    /// Apply an event to update aggregate state.
    ///
    /// This is called during event replay to rebuild aggregate state from
    /// history.
    ///
    /// When using `#[derive(Aggregate)]`, this dispatches to your `Apply<E>`
    /// implementations. For hand-written aggregates, implement this
    /// directly with a match expression.
    fn apply_event(&mut self, event: &Self::UpdateEvent);
}
// ANCHOR_END: aggregate_trait

/// Construct an aggregate from a specific creation event.
///
/// `Create<E>` is the counterpart to [`Apply<E>`] for the first event in a
/// stream. It allows aggregates with required fields to be initialised
/// properly without resorting to `Option<T>` or sentinel values.
///
/// Use the `create(EventType)` attribute on `#[derive(Aggregate)]` to wire
/// this up automatically. An event only needs [`Apply<E>`] as well if it can
/// also come later in a stream.
///
/// ```ignore
/// struct AccountOpened {
///     initial_balance: i64,
/// }
///
/// impl Create<AccountOpened> for Account {
///     fn create(event: &AccountOpened) -> Self {
///         Self { balance: event.initial_balance }
///     }
/// }
/// ```
// ANCHOR: create_trait
pub trait Create<E>: Sized {
    /// Construct `Self` from the creation event.
    fn create(event: &E) -> Self;
}
// ANCHOR_END: create_trait

/// Mutate an aggregate with a domain event.
///
/// `Apply<E>` is called while the repository rebuilds aggregate state, keeping
/// the domain logic focused on pure events rather than persistence concerns.
///
/// ```ignore
/// #[derive(Default)]
/// struct Account {
///     balance: i64,
/// }
///
/// impl Apply<FundsDeposited> for Account {
///     fn apply(&mut self, event: &FundsDeposited) {
///         self.balance += event.amount;
///     }
/// }
/// ```
// ANCHOR: apply_trait
pub trait Apply<E> {
    /// Apply `event` to update `self` in place.
    fn apply(&mut self, event: &E);
}
// ANCHOR_END: apply_trait

/// Entry point for command handling.
///
/// Each command type gets its own implementation, letting the aggregate express
/// validation logic in a strongly typed way.
///
/// ```ignore
/// impl Handle<DepositFunds> for Account {
///     type Error = AmountNotPositive;
///
///     fn handle(&self, command: &DepositFunds) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
///         if command.amount <= 0 {
///             return Err(AmountNotPositive);
///         }
///         Ok(vec![FundsDeposited { amount: command.amount }.into()])
///     }
/// }
/// ```
// ANCHOR: handle_trait
pub trait Handle<C>: Aggregate {
    /// Why this command can be rejected.
    ///
    /// Callers get exactly this type, in
    /// [`UpdateError::Rejected`](crate::command::UpdateError::Rejected) or
    /// [`UpsertError::Rejected`](crate::command::UpsertError::Rejected).
    /// Use `!` if the command is never rejected, or
    /// [`Infallible`](std::convert::Infallible) before Rust 1.100.
    ///
    /// This can be any type, but those errors only implement
    /// [`std::error::Error`] if this does.
    type Error;

    /// Handle a command and produce events.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`](Self::Error) if the command is
    /// invalid for the current aggregate state.
    fn handle(&self, command: &C) -> Result<Vec<Self::UpdateEvent>, Self::Error>;
}
// ANCHOR_END: handle_trait

/// The events of a new stream, returned by [`HandleCreate`].
///
/// The first event is a [`CreationEvent`](Aggregate::CreationEvent), so a
/// stream can't start with an event the aggregate can't be created from.
///
/// ```ignore
/// Created::new(AccountOpened { owner }).and(FundsDeposited { amount })
/// ```
// ANCHOR: created
pub struct Created<A: Aggregate> {
    pub(crate) first: A::CreationEvent,
    pub(crate) rest: Vec<A::UpdateEvent>,
}

impl<A: Aggregate> Created<A> {
    /// Start a stream with `event`.
    pub fn new(event: impl Into<A::CreationEvent>) -> Self {
        Self {
            first: event.into(),
            rest: Vec::new(),
        }
    }

    /// Add another event, saved together with the first.
    #[must_use]
    pub fn and(mut self, event: impl Into<A::UpdateEvent>) -> Self {
        self.rest.push(event.into());
        self
    }
}

/// Add any number of events, saved together with the first.
impl<A: Aggregate, E: Into<A::UpdateEvent>> Extend<E> for Created<A> {
    fn extend<I: IntoIterator<Item = E>>(&mut self, events: I) {
        self.rest.extend(events.into_iter().map(Into::into));
    }
}
// ANCHOR_END: created

/// Entry point for creation command handling.
///
/// `HandleCreate<C>` is used when the aggregate stream does not yet exist.
/// It allows create commands to have their own validation logic and error
/// type.
// ANCHOR: handle_create_trait
pub trait HandleCreate<C>: Aggregate + Sized {
    /// Why this command can be rejected, as in [`Handle::Error`].
    ///
    /// To use a command with [`upsert`](crate::repository::Repository::upsert), this must
    /// be the same type as its [`Handle::Error`].
    type Error;

    /// Handle a creation command and produce events.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`](Self::Error) if the
    /// command is invalid for a missing aggregate.
    fn handle_create(command: &C) -> Result<Created<Self>, Self::Error>;
}
// ANCHOR_END: handle_create_trait
