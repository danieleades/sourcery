//! Test utilities for event-sourced aggregates.
//!
//! This module provides testing utilities for event-sourced systems:
//!
//! - [`TestFramework`]: BDD-style unit testing for aggregates in isolation
//! - [`RepositoryTestExt`]: Extension trait for integration testing with real
//!   repositories
//!
//! # Unit Testing with [`TestFramework`]
//!
//! The [`TestFramework`] is inspired by [cqrs-es](https://crates.io/crates/cqrs-es)
//! for testing aggregate behaviour in isolation, without requiring a real event
//! store.
//!
//! ```ignore
//! use sourcery::test::TestFramework;
//!
//! #[test]
//! fn adding_value_produces_event() {
//!     TestFramework::<Counter>::new()
//!         .when_create(&AddValue { amount: 10 })
//!         .then_expect_events(&[
//!             CounterEvent::Added(ValueAdded { amount: 10 })
//!         ]);
//! }
//!
//! #[test]
//! fn cannot_subtract_more_than_balance() {
//!     TestFramework::<Counter>::given(&[
//!         CounterEvent::Added(ValueAdded { amount: 10 })
//!     ])
//!     .when(&SubtractValue { amount: 20 })
//!     .then_expect_error_message("insufficient value");
//! }
//! ```
//!
//! # Integration Testing with [`RepositoryTestExt`]
//!
//! For integration tests that need a real repository, use
//! [`RepositoryTestExt`]:
//!
//! ```ignore
//! use sourcery::test::RepositoryTestExt;
//!
//! // Seed initial events (e.g., for projection tests)
//! repo.seed_events::<Product>(&product_id, vec![
//!     ProductRestocked { sku: "SKU-001".into(), quantity: 100 }.into(),
//! ])?;
//!
//! // Simulate concurrent writes (e.g., for optimistic concurrency tests)
//! repo.inject_concurrent_event::<InventoryItem>(
//!     &item_id,
//!     ItemReserved { quantity: 20 }.into(),
//! )?;
//! ```

use std::{fmt, future::Future};

use nonempty::NonEmpty;
use thiserror::Error;

use crate::{
    aggregate::{Aggregate, Handle, HandleCreate},
    repository::Repository,
    store::{CommitError, EventStore, ExpectedVersion},
};

// =============================================================================
// Repository Test Extension Trait
// =============================================================================

/// Error type for seeding operations.
#[derive(Debug, Error)]
pub enum SeedError<StoreError>
where
    StoreError: std::error::Error + 'static,
{
    /// Failed to persist events to the store.
    #[error("failed to persist event: {0}")]
    Store(#[source] StoreError),
}

type SeedResult<S> = Result<(), SeedError<<S as EventStore>::Error>>;

/// Extension trait providing test utilities for [`Repository`].
///
/// These methods are designed for testing scenarios where you need to:
/// - Seed initial event history before testing commands or projections
/// - Simulate concurrent modifications from other processes
///
/// All methods bypass the normal command handling flow, allowing you to
/// set up test fixtures without going through aggregate business logic.
///
/// # Example
///
/// ```ignore
/// use sourcery::test::RepositoryTestExt;
///
/// // Seed initial state for a projection test
/// repo.seed_events::<Product>(&product_id, vec![
///     ProductRestocked { sku: "SKU-001".into(), quantity: 100 }.into(),
/// ])?;
///
/// // Simulate a concurrent write for optimistic concurrency testing
/// repo.inject_concurrent_event::<Product>(
///     &product_id,
///     ProductEvent::from(ProductRestocked { sku: "SKU-001".into(), quantity: 50 }),
/// )?;
/// ```
pub trait StoreAccess {
    type Store: EventStore;

    fn store(&self) -> &Self::Store;
}

impl<S, M> StoreAccess for Repository<S, M>
where
    S: EventStore,
{
    type Store = S;

    fn store(&self) -> &Self::Store {
        &self.store
    }
}

pub trait RepositoryTestExt: StoreAccess + Send {
    /// Seed events for an aggregate, bypassing command handlers.
    ///
    /// Events are serialised through the store, ensuring they can be loaded
    /// correctly. This is useful for setting up test fixtures without
    /// executing commands.
    ///
    /// # Arguments
    ///
    /// * `id` - The aggregate instance identifier
    /// * `events` - Events to append (must implement
    ///   [`crate::event::EventKind`] and [`serde::Serialize`])
    ///
    /// # Errors
    ///
    /// Returns [`SeedError::Store`] if persistence fails.
    fn seed_events<'a, A>(
        &'a mut self,
        id: &<Self::Store as EventStore>::Id,
        events: Vec<A::Event>,
    ) -> impl Future<Output = SeedResult<Self::Store>> + Send + 'a
    where
        A: Aggregate<Id = <Self::Store as EventStore>::Id>,
        <Self::Store as EventStore>::Metadata: Default + Clone,
    {
        let id = id.clone();
        async move {
            let Some(events) = NonEmpty::from_vec(events) else {
                return Ok(());
            };

            let metadata = <Self::Store as EventStore>::Metadata::default();
            self.store()
                .append(A::KIND, &id, ExpectedVersion::Any, events, &metadata)
                .await
                .map(|_| ())
                .map_err(|e| match e {
                    CommitError::Store(err) | CommitError::Serialization { source: err, .. } => {
                        SeedError::Store(err)
                    }
                    CommitError::Conflict(_) => unreachable!("any version is accepted"),
                })
        }
    }

    /// Inject a single event as if from a concurrent writer.
    ///
    /// This simulates what happens when another process appends events
    /// to the same aggregate stream. The event goes through the store's
    /// serialisation path.
    ///
    /// Use this to test optimistic concurrency conflict detection.
    ///
    /// # Arguments
    ///
    /// * `id` - The aggregate instance identifier
    /// * `event` - The event to inject
    ///
    /// # Errors
    ///
    /// Returns [`SeedError::Store`] if persistence fails.
    fn inject_concurrent_event<'a, A>(
        &'a mut self,
        id: &<Self::Store as EventStore>::Id,
        event: A::Event,
    ) -> impl Future<Output = SeedResult<Self::Store>> + Send + 'a
    where
        A: Aggregate<Id = <Self::Store as EventStore>::Id>,
        <Self::Store as EventStore>::Metadata: Default + Clone,
    {
        self.seed_events::<A>(id, vec![event])
    }

    /// Inject an event directly into the store using its serialisation.
    ///
    /// This bypasses repository logic and appends a single event to the
    /// aggregate stream. To simulate malformed payloads, use a custom
    /// `Serialize` implementation with the desired JSON shape.
    ///
    /// # Arguments
    ///
    /// * `aggregate_kind` - The aggregate type identifier (e.g.,
    ///   `Aggregate::KIND`)
    /// * `id` - The aggregate instance identifier
    /// * `event` - Event to serialise and persist
    /// * `metadata` - Event metadata to persist
    ///
    /// # Errors
    ///
    /// Returns a store error if persistence fails.
    fn inject_event<'a, E>(
        &'a mut self,
        aggregate_kind: &'a str,
        id: &'a <Self::Store as EventStore>::Id,
        event: E,
        metadata: <Self::Store as EventStore>::Metadata,
    ) -> impl Future<Output = Result<(), <Self::Store as EventStore>::Error>> + Send + 'a
    where
        E: crate::event::EventKind + serde::Serialize + Send + Sync + 'a,
        <Self::Store as EventStore>::Metadata: Clone,
    {
        async move {
            self.store()
                .append(
                    aggregate_kind,
                    id,
                    ExpectedVersion::Any,
                    NonEmpty::singleton(event),
                    &metadata,
                )
                .await
                .map(|_| ())
                .map_err(|e| match e {
                    CommitError::Store(err) | CommitError::Serialization { source: err, .. } => err,
                    CommitError::Conflict(_) => unreachable!("any version is accepted"),
                })
        }
    }
}

impl<T> RepositoryTestExt for T where T: StoreAccess + Send {}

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
pub struct TestFramework<A: Aggregate> {
    aggregate: Option<A>,
}

impl<A: Aggregate> TestFramework<A> {
    /// Start a test scenario with no existing aggregate stream.
    ///
    /// Use [`when_create`](Self::when_create) to execute creation commands.
    #[must_use]
    pub const fn new() -> Self {
        Self { aggregate: None }
    }

    /// Start a test scenario with previous events already applied.
    ///
    /// The first event is applied via [`Aggregate::create`], then the
    /// remaining events are applied in order with [`Aggregate::apply`]
    /// before the command is executed.
    ///
    /// Pass an empty slice `&[]` to represent a stream that does not yet
    /// exist. In that case, use [`when_create`](Self::when_create) to test
    /// creation commands.
    #[must_use]
    pub fn given(events: &[A::Event]) -> Self {
        let mut iter = events.iter();
        let aggregate = iter.next().map(|first| {
            let mut aggregate = A::create(first);
            for event in iter {
                aggregate.apply(event);
            }
            aggregate
        });

        Self { aggregate }
    }
}

impl<A: Aggregate> Default for TestFramework<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Aggregate> TestFramework<A> {
    /// Execute a creation command against a stream that does not yet exist.
    ///
    /// Returns a `TestResult` that can be used to verify the outcome.
    ///
    /// # Panics
    ///
    /// Panics if the framework already has aggregate state from
    /// [`given`](Self::given) or [`and`](Self::and).
    #[must_use]
    pub fn when_create<C>(self, command: &C) -> TestResult<A>
    where
        A: HandleCreate<C>,
    {
        assert!(
            self.aggregate.is_none(),
            "cannot execute creation command: aggregate state already exists"
        );

        let result = <A as HandleCreate<C>>::handle_create(command).map_err(Into::into);
        TestResult { result }
    }

    /// Execute a command against an existing aggregate.
    ///
    /// Returns a `TestResult` that can be used to verify the outcome.
    ///
    /// # Panics
    ///
    /// Panics if no aggregate exists. Use [`when_create`](Self::when_create)
    /// for creation commands.
    #[must_use]
    pub fn when<C>(self, command: &C) -> TestResult<A>
    where
        A: Handle<C>,
    {
        let aggregate = self.aggregate.expect(
            "cannot execute update command without aggregate state; use when_create() for \
             creation commands or seed with given()",
        );

        let result = aggregate.handle(command).map_err(Into::into);
        TestResult { result }
    }

    /// Add more events to the aggregate state before executing a command.
    ///
    /// Useful for building up complex state in multiple steps.
    #[must_use]
    pub fn and(mut self, events: Vec<A::Event>) -> Self {
        for event in events {
            match self.aggregate.as_mut() {
                Some(aggregate) => aggregate.apply(&event),
                None => self.aggregate = Some(A::create(&event)),
            }
        }
        self
    }
}

/// Result of executing a command, ready for assertions.
pub struct TestResult<A: Aggregate> {
    result: Result<Vec<A::Event>, A::Error>,
}

impl<A: Aggregate> TestResult<A> {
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
        A::Error: fmt::Debug,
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
        A::Error: fmt::Debug,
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
    pub fn then_expect_error_eq(self, expected: &A::Error)
    where
        A::Event: fmt::Debug,
        A::Error: PartialEq + fmt::Debug,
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
        A::Error: fmt::Display,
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
    pub fn inspect_result(self) -> Result<Vec<A::Event>, A::Error> {
        self.result
    }
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::{
        event::{DomainEvent, EventDecodeError, EventKind, ProjectionEvent},
        store::StoredEvent,
    };

    // Test fixtures
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct ValueAdded {
        amount: i32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct ValueSubtracted {
        amount: i32,
    }

    impl DomainEvent for ValueAdded {
        const KIND: &'static str = "value-added";
    }

    impl DomainEvent for ValueSubtracted {
        const KIND: &'static str = "value-subtracted";
    }

    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
    #[serde(untagged)]
    enum CounterEvent {
        Added(ValueAdded),
        Subtracted(ValueSubtracted),
    }

    impl EventKind for CounterEvent {
        fn kind(&self) -> &'static str {
            match self {
                Self::Added(e) => e.kind(),
                Self::Subtracted(e) => e.kind(),
            }
        }
    }

    impl ProjectionEvent for CounterEvent {
        const EVENT_KINDS: &'static [&'static str] = &[ValueAdded::KIND, ValueSubtracted::KIND];

        fn from_stored<S: EventStore>(
            _: &StoredEvent<S::Id, S::Position, S::Data, S::Metadata>,
            _: &S,
        ) -> Result<Self, EventDecodeError<S::Error>> {
            unreachable!("`TestFramework` doesn't store events")
        }
    }

    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Counter {
        value: i32,
    }

    impl Aggregate for Counter {
        type Error = String;
        type Event = CounterEvent;
        type Id = String;

        const KIND: &'static str = "counter";

        fn create(event: &Self::Event) -> Self {
            match event {
                CounterEvent::Added(e) => Self { value: e.amount },
                CounterEvent::Subtracted(e) => Self { value: -e.amount },
            }
        }

        fn apply(&mut self, event: &Self::Event) {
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
        type HandleError = Self::Error;

        fn handle(&self, command: &AddValue) -> Result<Vec<Self::Event>, Self::Error> {
            if command.amount <= 0 {
                return Err("amount must be positive".to_string());
            }
            Ok(vec![CounterEvent::Added(ValueAdded {
                amount: command.amount,
            })])
        }
    }

    impl HandleCreate<AddValue> for Counter {
        type HandleCreateError = Self::Error;

        fn handle_create(command: &AddValue) -> Result<Vec<Self::Event>, Self::HandleCreateError> {
            if command.amount <= 0 {
                return Err("amount must be positive".to_string());
            }
            Ok(vec![CounterEvent::Added(ValueAdded {
                amount: command.amount,
            })])
        }
    }

    impl Handle<SubtractValue> for Counter {
        type HandleError = Self::Error;

        fn handle(&self, command: &SubtractValue) -> Result<Vec<Self::Event>, Self::Error> {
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

    type CounterTest = TestFramework<Counter>;

    #[test]
    fn new_stream_when_create_then_produces_event() {
        CounterTest::new()
            .when_create(&AddValue { amount: 10 })
            .then_expect_events(&[CounterEvent::Added(ValueAdded { amount: 10 })]);
    }

    #[test]
    fn given_events_when_subtract_then_produces_event() {
        CounterTest::given(&[CounterEvent::Added(ValueAdded { amount: 20 })])
            .when(&SubtractValue { amount: 5 })
            .then_expect_events(&[CounterEvent::Subtracted(ValueSubtracted { amount: 5 })]);
    }

    #[test]
    fn given_insufficient_balance_when_subtract_then_error() {
        CounterTest::given(&[CounterEvent::Added(ValueAdded { amount: 10 })])
            .when(&SubtractValue { amount: 20 })
            .then_expect_error();
    }

    #[test]
    fn given_insufficient_balance_when_subtract_then_error_message() {
        CounterTest::given(&[CounterEvent::Added(ValueAdded { amount: 10 })])
            .when(&SubtractValue { amount: 20 })
            .then_expect_error_message("insufficient value");
    }

    #[test]
    fn given_events_and_more_events_when_command() {
        CounterTest::given(&[CounterEvent::Added(ValueAdded { amount: 10 })])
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
    fn inspect_result_returns_raw_result() {
        let result = CounterTest::new()
            .when_create(&AddValue { amount: 10 })
            .inspect_result();

        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 1);
    }

    struct NoOp;

    impl Handle<NoOp> for Counter {
        type HandleError = Self::Error;

        fn handle(&self, _: &NoOp) -> Result<Vec<Self::Event>, Self::Error> {
            Ok(vec![])
        }
    }

    #[test]
    fn no_op_command_produces_no_events() {
        CounterTest::given(&[CounterEvent::Added(ValueAdded { amount: 10 })])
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
    use crate::{
        event::{DomainEvent, EventDecodeError, EventKind, ProjectionEvent},
        store::inmemory,
    };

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

    impl EventKind for ScoreEvent {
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

    impl ProjectionEvent for ScoreEvent {
        const EVENT_KINDS: &'static [&'static str] = &[PointsAdded::KIND];

        fn from_stored<S: crate::store::EventStore>(
            stored: &crate::store::StoredEvent<S::Id, S::Position, S::Data, S::Metadata>,
            store: &S,
        ) -> Result<Self, EventDecodeError<S::Error>> {
            match stored.kind() {
                "points-added" => Ok(Self::Added(
                    store
                        .decode_event(stored)
                        .map_err(EventDecodeError::Store)?,
                )),
                _ => Err(EventDecodeError::UnknownKind {
                    kind: stored.kind().to_string(),
                    expected: Self::EVENT_KINDS,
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
        type Error = String;
        type Event = ScoreEvent;
        type Id = String;

        const KIND: &'static str = "score";

        fn create(event: &Self::Event) -> Self {
            let mut this = Self::default();
            this.apply(event);
            this
        }

        fn apply(&mut self, event: &Self::Event) {
            match event {
                ScoreEvent::Added(e) => self.total += e.points,
            }
        }
    }

    #[tokio::test]
    async fn seed_events_appends_typed_events() {
        let store: inmemory::Store<String, ()> = inmemory::Store::new();
        let mut repo = Repository::new(store);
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

        // Verify events are loadable
        let loaded: Score = repo.load(&id).await.unwrap().expect("score should exist");
        assert_eq!(loaded.total, 30);
    }

    #[tokio::test]
    async fn inject_concurrent_event_appends_single_event() {
        let event_store: inmemory::Store<String, ()> = inmemory::Store::new();
        let mut repo = Repository::new(event_store);
        let id = "s1".to_string();

        // Seed initial state
        repo.seed_events::<Score>(&id, vec![PointsAdded { points: 100 }.into()])
            .await
            .unwrap();

        // Inject concurrent event
        repo.inject_concurrent_event::<Score>(&id, PointsAdded { points: 50 }.into())
            .await
            .unwrap();

        // Verify both events are reflected
        let loaded: Score = repo.load(&id).await.unwrap().expect("score should exist");
        assert_eq!(loaded.total, 150);
    }

    #[tokio::test]
    async fn inject_event_appends_serialized_payload() {
        let event_store: inmemory::Store<String, ()> = inmemory::Store::new();
        let mut repo = Repository::new(event_store);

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
