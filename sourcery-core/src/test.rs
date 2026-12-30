//! Test utilities for event-sourced aggregates.
//!
//! This module provides testing utilities for event-sourced systems:
//!
//! - [`Framework`]: BDD-style unit testing for aggregates in isolation
//! - [`RepositoryExt`]: Extension trait for integration testing with real
//!   repositories
//!
//! # Unit Testing with [`Framework`]
//!
//! The [`Framework`] is inspired by [cqrs-es](https://crates.io/crates/cqrs-es)
//! for testing aggregate behaviour in isolation, without requiring a real event
//! store.
//!
//! ```ignore
//! use sourcery::test;
//!
//! #[test]
//! fn adding_value_produces_event() {
//!     test::Framework::<Counter>::new()
//!         .when_create(&AddValue { amount: 10 })
//!         .then_expect_events(&[
//!             CounterEvent::Added(ValueAdded { amount: 10 })
//!         ]);
//! }
//!
//! #[test]
//! fn cannot_subtract_more_than_balance() {
//!     test::Framework::<Counter>::given(Created::new(ValueAdded { amount: 10 }))
//!     .when(&SubtractValue { amount: 20 })
//!     .then_expect_error_message("insufficient value");
//! }
//! ```
//!
//! # Integration Testing with [`RepositoryExt`]
//!
//! For integration tests that need a real repository, use
//! [`RepositoryExt`]:
//!
//! ```ignore
//! use sourcery::test::RepositoryExt;
//!
//! // Seed initial events (e.g., for projection tests)
//! repo.seed_events::<Product>(&product_id, vec![
//!     ProductRestocked { sku: "SKU-001".into(), quantity: 100 }.into(),
//! ])
//! .await?;
//!
//! // Simulate concurrent writes (e.g., for optimistic concurrency tests)
//! repo.seed_events::<InventoryItem>(&item_id, vec![ItemReserved { quantity: 20 }.into()])
//!     .await?;
//! ```

use std::{fmt, future::Future};

use nonempty::NonEmpty;
use serde::Serialize;

use crate::{
    aggregate::{Aggregate, Created, Handle, HandleCreate},
    event,
    key::StorageKey,
    repository::Repository,
};

// =============================================================================
// Repository Test Extension Trait
// =============================================================================

/// Test helpers for a [`Repository`].
///
/// They save events directly, without running commands, so that a test can set
/// up history or act as another writer.
///
/// ```ignore
/// use sourcery::test::RepositoryExt;
///
/// repo.seed_events::<Product>(&product_id, vec![Restocked { quantity: 100 }.into()])
///     .await?;
/// ```
pub trait RepositoryExt {
    /// The repository's event store.
    type Store: event::Store;

    /// Append events to an aggregate's stream, whatever its version.
    ///
    /// To simulate a conflict, call this between loading an aggregate and
    /// saving it.
    ///
    /// # Errors
    ///
    /// Returns the store's error if the events can't be saved.
    fn seed_events<'a, A>(
        &'a self,
        id: &'a A::Id,
        events: Vec<A::Event>,
    ) -> impl Future<Output = Result<(), <Self::Store as event::Store>::Error>> + Send + 'a
    where
        A: Aggregate + 'a,
        A::Id: StorageKey<<Self::Store as event::Store>::Id> + Sync,
        A::Event: event::Kind + Serialize + Send + Sync,
        <Self::Store as event::Store>::Metadata: Default + Clone;

    /// Append one event to any stream, given its raw kind and key.
    ///
    /// Use this for events that the aggregate wouldn't produce. To simulate a
    /// malformed one, use a custom `Serialize` impl.
    ///
    /// # Errors
    ///
    /// Returns the store's error if the event can't be saved.
    fn inject_event<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        id: &'a <Self::Store as event::Store>::Id,
        event: E,
        metadata: <Self::Store as event::Store>::Metadata,
    ) -> impl Future<Output = Result<(), <Self::Store as event::Store>::Error>> + Send + 'a
    where
        E: event::Kind + Serialize + Send + Sync + 'a,
        <Self::Store as event::Store>::Metadata: Clone;
}

impl<S: event::Store, M: Sync> RepositoryExt for Repository<S, M> {
    type Store = S;

    async fn seed_events<'a, A>(
        &'a self,
        id: &'a A::Id,
        events: Vec<A::Event>,
    ) -> Result<(), S::Error>
    where
        A: Aggregate + 'a,
        A::Id: StorageKey<S::Id> + Sync,
        A::Event: event::Kind + Serialize + Send + Sync,
        S::Metadata: Default + Clone,
    {
        match NonEmpty::from_vec(events) {
            Some(events) => {
                append(
                    &self.store,
                    A::KIND,
                    &id.to_key(),
                    events,
                    &S::Metadata::default(),
                )
                .await
            }
            None => Ok(()),
        }
    }

    async fn inject_event<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        id: &'a S::Id,
        event: E,
        metadata: S::Metadata,
    ) -> Result<(), S::Error>
    where
        E: event::Kind + Serialize + Send + Sync + 'a,
        S::Metadata: Clone,
    {
        let events = NonEmpty::singleton(event);
        append(&self.store, aggregate_kind, id, events, &metadata).await
    }
}

async fn append<S, E>(
    store: &S,
    aggregate_kind: &str,
    id: &S::Id,
    events: NonEmpty<E>,
    metadata: &S::Metadata,
) -> Result<(), S::Error>
where
    S: event::Store,
    S::Metadata: Clone,
    E: event::Kind + Serialize + Send + Sync,
{
    match store
        .commit_events(aggregate_kind, id, events, metadata)
        .await
    {
        Ok(_) => Ok(()),
        Err(
            event::CommitError::Store(error)
            | event::CommitError::Serialization { source: error, .. },
        ) => Err(error),
    }
}

// =============================================================================
// Test Framework for Aggregate Unit Testing
// =============================================================================

/// Test executor for aggregate testing using a given-when-then pattern.
///
/// This allows testing aggregate behaviour without persistence,
/// focusing on the pure command handling logic.
///
/// # Type Parameters
///
/// * `A` - The aggregate type being tested
pub struct Framework<A: Aggregate> {
    aggregate: Option<A>,
}

impl<A: Aggregate> Framework<A> {
    /// Start a test scenario with no existing aggregate stream.
    ///
    /// Use [`when_create`](Self::when_create) to execute creation commands.
    #[must_use]
    pub const fn new() -> Self {
        Self { aggregate: None }
    }

    /// Start a test scenario with previous events already applied.
    ///
    /// Use [`new`](Self::new) for a stream that does not exist yet.
    #[must_use]
    pub fn given(events: Created<A>) -> Self {
        let Created { first, rest } = events;
        let mut aggregate = A::from_first_event(&first);
        for event in rest {
            aggregate.apply_event(&event);
        }
        Self {
            aggregate: Some(aggregate),
        }
    }
}

impl<A: Aggregate> Default for Framework<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Aggregate> Framework<A> {
    /// Execute a creation command against a stream that does not yet exist.
    ///
    /// Returns an [`Outcome`] to check against what you expect.
    ///
    /// # Panics
    ///
    /// Panics if the framework already has aggregate state from
    /// [`given`](Self::given) or [`and`](Self::and).
    #[must_use]
    #[track_caller]
    pub fn when_create<C>(self, command: &C) -> Outcome<A, A::Error>
    where
        A: HandleCreate<C>,
    {
        assert!(
            self.aggregate.is_none(),
            "cannot execute creation command: aggregate state already exists"
        );

        let result = <A as HandleCreate<C>>::handle_create(command).map(|created| {
            std::iter::once(created.first.into())
                .chain(created.rest.into_iter().map(Into::into))
                .collect()
        });
        Outcome { result }
    }

    /// Execute a command against an existing aggregate.
    ///
    /// Returns an [`Outcome`] to check against what you expect.
    ///
    /// # Panics
    ///
    /// Panics if no aggregate exists. Use [`when_create`](Self::when_create)
    /// for creation commands.
    #[must_use]
    #[track_caller]
    pub fn when<C>(self, command: &C) -> Outcome<A, A::Error>
    where
        A: Handle<C>,
    {
        let aggregate = self.aggregate.expect(
            "cannot execute update command without aggregate state; use when_create() for \
             creation commands or seed with given()",
        );

        let result = aggregate
            .handle(command)
            .map(|events| events.into_iter().map(Into::into).collect());
        Outcome { result }
    }

    /// Add more events to the aggregate state before executing a command.
    ///
    /// Useful for building up complex state in multiple steps.
    ///
    /// # Panics
    ///
    /// Panics if no aggregate exists. Start with [`given`](Self::given).
    #[must_use]
    #[track_caller]
    pub fn and(mut self, events: Vec<A::UpdateEvent>) -> Self {
        let aggregate = self
            .aggregate
            .as_mut()
            .expect("cannot add events without aggregate state; start with given()");
        for event in events {
            aggregate.apply_event(&event);
        }
        self
    }
}

/// Result of executing a command, ready for assertions.
pub struct Outcome<A: Aggregate, E> {
    result: Result<Vec<A::Event>, E>,
}

impl<A: Aggregate, E> Outcome<A, E> {
    /// Assert that the command produced exactly the expected events.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - The command returned an error
    /// - The events don't match the expected events
    #[track_caller]
    pub fn then_expect_events(self, expected: &[A::Event])
    where
        A::Event: PartialEq + fmt::Debug,
        E: fmt::Debug,
    {
        match self.result {
            Ok(events) => {
                assert_eq!(
                    events, expected,
                    "Expected events did not match actual events"
                );
            }
            Err(error) => {
                panic!("Expected events but got error: {error:?}");
            }
        }
    }

    /// Assert that the command produced no events.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - The command returned an error
    /// - The command produced any events
    #[track_caller]
    pub fn then_expect_no_events(self)
    where
        A::Event: fmt::Debug,
        E: fmt::Debug,
    {
        match self.result {
            Ok(events) => {
                assert!(events.is_empty(), "Expected no events but got: {events:?}");
            }
            Err(error) => {
                panic!("Expected no events but got error: {error:?}");
            }
        }
    }

    /// Assert that the command returned an error.
    ///
    /// # Panics
    ///
    /// Panics if the command succeeded.
    #[track_caller]
    pub fn then_expect_error(self)
    where
        A::Event: fmt::Debug,
    {
        if let Ok(events) = self.result {
            panic!("Expected error but got events: {events:?}");
        }
    }

    /// Assert that the command returned a specific error.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - The command succeeded
    /// - The error doesn't match the expected error
    #[track_caller]
    pub fn then_expect_error_eq(self, expected: &E)
    where
        A::Event: fmt::Debug,
        E: PartialEq + fmt::Debug,
    {
        match self.result {
            Ok(events) => {
                panic!("Expected error but got events: {events:?}");
            }
            Err(error) => {
                assert_eq!(
                    error, *expected,
                    "Expected error did not match actual error"
                );
            }
        }
    }

    /// Assert that the command returned an error containing the given message.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// - The command succeeded
    /// - The error message doesn't contain the expected substring
    #[track_caller]
    pub fn then_expect_error_message(self, expected_substring: &str)
    where
        A::Event: fmt::Debug,
        E: fmt::Display,
    {
        match self.result {
            Ok(events) => {
                panic!("Expected error but got events: {events:?}");
            }
            Err(error) => {
                let error_msg = error.to_string();
                assert!(
                    error_msg.contains(expected_substring),
                    "Expected error message to contain '{expected_substring}' but got: {error_msg}"
                );
            }
        }
    }

    /// Get the raw result for custom assertions.
    ///
    /// This is useful when you need more complex validation logic
    /// that isn't covered by the built-in assertion methods.
    ///
    /// # Errors
    ///
    /// Returns any command handling error produced by the aggregate.
    pub fn into_result(self) -> Result<Vec<A::Event>, E> {
        self.result
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;

    // Test fixtures
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct ValueAdded {
        amount: i32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct ValueSubtracted {
        amount: i32,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum CounterEvent {
        Added(ValueAdded),
        Subtracted(ValueSubtracted),
    }

    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Counter {
        value: i32,
    }

    impl Aggregate for Counter {
        type CreationEvent = CounterEvent;
        type Event = CounterEvent;
        type Id = String;
        type UpdateEvent = CounterEvent;

        const KIND: &'static str = "counter";

        fn from_first_event(event: &Self::Event) -> Self {
            match event {
                CounterEvent::Added(e) => Self { value: e.amount },
                CounterEvent::Subtracted(e) => Self { value: -e.amount },
            }
        }

        fn apply_event(&mut self, event: &Self::Event) {
            match event {
                CounterEvent::Added(e) => self.value += e.amount,
                CounterEvent::Subtracted(e) => self.value -= e.amount,
            }
        }
    }

    struct AddValue {
        amount: i32,
    }

    struct SubtractValue {
        amount: i32,
    }

    impl Handle<AddValue> for Counter {
        type Error = String;

        fn handle(&self, command: &AddValue) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
            if command.amount <= 0 {
                return Err("amount must be positive".to_string());
            }
            Ok(vec![CounterEvent::Added(ValueAdded {
                amount: command.amount,
            })])
        }
    }

    impl HandleCreate<AddValue> for Counter {
        type Error = String;

        fn handle_create(command: &AddValue) -> Result<Created<Self>, Self::Error> {
            if command.amount <= 0 {
                return Err("amount must be positive".to_string());
            }
            Ok(Created::new(CounterEvent::Added(ValueAdded {
                amount: command.amount,
            })))
        }
    }

    impl Handle<SubtractValue> for Counter {
        type Error = String;

        fn handle(&self, command: &SubtractValue) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
            if command.amount <= 0 {
                return Err("amount must be positive".to_string());
            }
            if self.value < command.amount {
                return Err("insufficient value".to_string());
            }
            Ok(vec![CounterEvent::Subtracted(ValueSubtracted {
                amount: command.amount,
            })])
        }
    }

    type CounterTest = Framework<Counter>;

    #[test]
    fn new_stream_when_create_then_produces_event() {
        CounterTest::new()
            .when_create(&AddValue { amount: 10 })
            .then_expect_events(&[CounterEvent::Added(ValueAdded { amount: 10 })]);
    }

    #[test]
    fn given_events_when_subtract_then_produces_event() {
        CounterTest::given(Created::new(CounterEvent::Added(ValueAdded { amount: 20 })))
            .when(&SubtractValue { amount: 5 })
            .then_expect_events(&[CounterEvent::Subtracted(ValueSubtracted { amount: 5 })]);
    }

    #[test]
    fn given_insufficient_balance_when_subtract_then_error() {
        CounterTest::given(Created::new(CounterEvent::Added(ValueAdded { amount: 10 })))
            .when(&SubtractValue { amount: 20 })
            .then_expect_error();
    }

    #[test]
    fn given_insufficient_balance_when_subtract_then_error_message() {
        CounterTest::given(Created::new(CounterEvent::Added(ValueAdded { amount: 10 })))
            .when(&SubtractValue { amount: 20 })
            .then_expect_error_message("insufficient value");
    }

    #[test]
    fn given_events_and_more_events_when_command() {
        CounterTest::given(Created::new(CounterEvent::Added(ValueAdded { amount: 10 })))
            .and(vec![CounterEvent::Added(ValueAdded { amount: 5 })])
            .when(&SubtractValue { amount: 12 })
            .then_expect_events(&[CounterEvent::Subtracted(ValueSubtracted { amount: 12 })]);
    }

    #[test]
    fn invalid_command_returns_error() {
        CounterTest::new()
            .when_create(&AddValue { amount: -5 })
            .then_expect_error_message("amount must be positive");
    }

    #[test]
    fn into_result_returns_raw_result() {
        let result = CounterTest::new()
            .when_create(&AddValue { amount: 10 })
            .into_result();

        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 1);
    }

    struct NoOp;

    impl Handle<NoOp> for Counter {
        type Error = String;

        fn handle(&self, _: &NoOp) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
            Ok(vec![])
        }
    }

    #[test]
    fn no_op_command_produces_no_events() {
        CounterTest::given(Created::new(CounterEvent::Added(ValueAdded { amount: 10 })))
            .when(&NoOp)
            .then_expect_no_events();
    }

    #[test]
    #[should_panic(expected = "cannot execute update command without aggregate state")]
    fn when_panics_without_existing_state() {
        CounterTest::new().when(&NoOp).then_expect_no_events();
    }

    #[test]
    fn then_expect_error_eq_matches_error_value() {
        CounterTest::new()
            .when_create(&AddValue { amount: -5 })
            .then_expect_error_eq(&"amount must be positive".to_string());
    }
}

#[cfg(test)]
mod repository_test_ext_tests {
    use super::*;
    use crate::event::{self, Decode, DomainEvent, Store as _, inmemory};

    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    struct PointsAdded {
        points: i32,
    }

    impl DomainEvent for PointsAdded {
        const KIND: &'static str = "points-added";
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum ScoreEvent {
        Added(PointsAdded),
    }

    impl event::Kind for ScoreEvent {
        fn kind(&self) -> &'static str {
            match self {
                Self::Added(_) => PointsAdded::KIND,
            }
        }
    }

    impl serde::Serialize for ScoreEvent {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            match self {
                Self::Added(inner) => inner.serialize(serializer),
            }
        }
    }

    impl Decode for ScoreEvent {
        const KINDS: &'static [&'static str] = &[PointsAdded::KIND];

        fn from_stored<S: crate::event::Store>(
            stored: &crate::event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
            store: &S,
        ) -> Result<Self, crate::event::DecodeError<S::Error>> {
            match stored.kind.as_str() {
                "points-added" => Ok(Self::Added(
                    store
                        .decode_event(stored)
                        .map_err(crate::event::DecodeError::Store)?,
                )),
                _ => Err(crate::event::DecodeError::UnexpectedKind {
                    kind: stored.kind.clone(),
                    expected: Self::KINDS,
                }),
            }
        }
    }

    impl From<PointsAdded> for ScoreEvent {
        fn from(e: PointsAdded) -> Self {
            Self::Added(e)
        }
    }

    #[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
    struct Score {
        total: i32,
    }

    impl Aggregate for Score {
        type CreationEvent = ScoreEvent;
        type Event = ScoreEvent;
        type Id = String;
        type UpdateEvent = ScoreEvent;

        const KIND: &'static str = "score";

        fn from_first_event(event: &Self::Event) -> Self {
            let mut this = Self::default();
            this.apply_event(event);
            this
        }

        fn apply_event(&mut self, event: &Self::Event) {
            match event {
                ScoreEvent::Added(e) => self.total += e.points,
            }
        }
    }

    #[tokio::test]
    async fn seed_events_appends_typed_events() {
        let store: inmemory::Store<String, ()> = inmemory::Store::new();
        let repo = Repository::new(store);
        let id = "s1".to_string();

        repo.seed_events::<Score>(
            &id,
            vec![
                PointsAdded { points: 10 }.into(),
                PointsAdded { points: 20 }.into(),
            ],
        )
        .await
        .unwrap();

        assert_eq!(
            repo.event_store()
                .stream_version(Score::KIND, &id)
                .await
                .unwrap(),
            Some(1)
        );

        // Verify events are loadable
        let loaded: Score = repo.load(&id).await.unwrap().expect("score should exist");
        assert_eq!(loaded.total, 30);
    }

    #[tokio::test]
    async fn inject_event_appends_serialized_payload() {
        let event_store: inmemory::Store<String, ()> = inmemory::Store::new();
        let repo = Repository::new(event_store);

        repo.inject_event(
            "score",
            &"s1".to_string(),
            ScoreEvent::Added(PointsAdded { points: 42 }),
            (),
        )
        .await
        .unwrap();

        // Verify event is loadable
        let loaded: Score = repo
            .load(&"s1".to_string())
            .await
            .unwrap()
            .expect("score should exist");
        assert_eq!(loaded.total, 42);
    }
}
