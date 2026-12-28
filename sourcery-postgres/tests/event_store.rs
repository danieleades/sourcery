//! Integration tests for the `PostgreSQL` event store.
//!
//! These tests require Docker to be running and will spin up a `PostgreSQL`
//! container using testcontainers.

use nonempty::NonEmpty;
use serde::{Deserialize, Serialize};
use sourcery_core::{
    event::DomainEvent,
    store::{CommitError, EventFilter, EventStore, ExpectedVersion},
};
use sourcery_postgres::Store;
use sqlx::PgPool;
use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;
use uuid::Uuid;

/// Simple metadata type for tests.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct TestMetadata {
    user_id: String,
}

/// Test event type
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct TestEvent {
    data: String,
}

impl DomainEvent for TestEvent {
    const KIND: &'static str = "test-event";
}

/// A domain-newtype aggregate id, proving the store is generic over `Id`: any
/// `Display + FromStr` type is stored in the `TEXT` key column. Parsing back
/// from the column is infallible here (it wraps a `String`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sku(String);

impl std::fmt::Display for Sku {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for Sku {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_string()))
    }
}

/// Test helper to set up a `PostgreSQL` container and connection pool.
struct TestDb {
    _container: ContainerAsync<Postgres>,
    pool: PgPool,
}

impl TestDb {
    async fn new() -> Self {
        // PostgreSQL 13+ is required for `pg_current_xact_id()` / `xid8`.
        let container = Postgres::default().with_tag("17").start().await.unwrap();
        let host = container.get_host().await.unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();

        let connection_string = format!("postgres://postgres:postgres@{host}:{port}/postgres");
        let pool = PgPool::connect(&connection_string).await.unwrap();

        Self {
            _container: container,
            pool,
        }
    }
}

/// Helper function to create a test event
fn test_event(data: &str) -> TestEvent {
    TestEvent {
        data: data.to_string(),
    }
}

/// Helper function to create test metadata
fn test_metadata(user_id: &str) -> TestMetadata {
    TestMetadata {
        user_id: user_id.to_string(),
    }
}

#[tokio::test]
async fn migrate_creates_event_tables() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());

    store.migrate().await.unwrap();

    // Verify the tables exist
    let streams: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM es_streams")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let events: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM es_events")
        .fetch_one(&db.pool)
        .await
        .unwrap();

    assert_eq!(streams.0, 0);
    assert_eq!(events.0, 0);
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());

    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
}

#[tokio::test]
async fn append_creates_a_new_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let events = NonEmpty::singleton(test_event("data"));
    let metadata = test_metadata("user1");

    let result = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            events,
            &metadata,
        )
        .await
        .unwrap();

    assert!(result.last_position > 0);
}

#[tokio::test]
async fn append_expecting_no_stream_conflicts_with_an_existing_one() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // First commit succeeds
    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("data")),
            &metadata,
        )
        .await
        .unwrap();

    // Second commit expecting new stream should fail
    let result = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("data")),
            &metadata,
        )
        .await;

    assert!(matches!(result, Err(CommitError::Conflict(_))));
}

#[tokio::test]
async fn append_at_the_expected_version_succeeds() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // Create stream
    let first = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Commit with correct expected version
    let second = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Exact(first.last_position),
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await
        .unwrap();

    assert!(second.last_position > first.last_position);
}

#[tokio::test]
async fn append_at_the_wrong_version_conflicts() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // Create stream
    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Commit with wrong expected version
    let result = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Exact(999), // Wrong version
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await;

    assert!(matches!(result, Err(CommitError::Conflict(_))));
}

#[tokio::test]
async fn load_events_returns_stored_events() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("created data")),
            &metadata,
        )
        .await
        .unwrap();

    let filters = vec![EventFilter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];

    let events = store.load_events(&filters).await.unwrap();

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind(), "test-event");
    assert_eq!(events[0].aggregate_id(), &id);
}

#[tokio::test]
async fn load_events_deduplicates_events_matched_by_multiple_filters() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("created data")),
            &metadata,
        )
        .await
        .unwrap();

    // Two overlapping filters both match the single committed event: a global
    // by-kind filter and an aggregate-scoped filter for the same kind. The
    // event must be returned exactly once (matching in-memory store semantics),
    // otherwise a projection would apply it twice.
    let filters = vec![
        EventFilter::for_event("test-event"),
        EventFilter::for_aggregate("test-event", "test.aggregate", id),
    ];

    let events = store.load_events(&filters).await.unwrap();

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].aggregate_id(), &id);
}

#[tokio::test]
async fn load_events_with_after_position_filter() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // Commit first event
    let first = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Commit second event
    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Exact(first.last_position),
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await
        .unwrap();

    // Load only events after the first position
    let filters = vec![
        EventFilter::for_aggregate("test-event", "test.aggregate", id).after(first.last_position),
    ];

    let events = store.load_events(&filters).await.unwrap();

    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn append_saves_every_event_in_order() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    let events = NonEmpty::from_vec(vec![
        test_event("first"),
        test_event("second"),
        test_event("third"),
    ])
    .unwrap();

    let result = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            events,
            &metadata,
        )
        .await
        .unwrap();

    // Load all events
    let filters = vec![EventFilter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let loaded = store.load_events(&filters).await.unwrap();

    assert_eq!(loaded.len(), 3);

    // Positions should be monotonically increasing
    assert!(loaded[0].position() < loaded[1].position());
    assert!(loaded[1].position() < loaded[2].position());
    assert_eq!(loaded[2].position(), result.last_position);
}

#[tokio::test]
async fn events_are_ordered_by_position() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id1 = Uuid::new_v4();
    let id2 = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // Create events in different streams
    store
        .append(
            "test.aggregate",
            &id1,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("stream1-first")),
            &metadata,
        )
        .await
        .unwrap();

    store
        .append(
            "test.aggregate",
            &id2,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("stream2-first")),
            &test_metadata("user2"),
        )
        .await
        .unwrap();

    // Load all events (across both streams)
    let filters = vec![EventFilter {
        event_kind: "test-event".to_string(),
        aggregate_kind: Some("test.aggregate".to_string()),
        aggregate_id: None,
        after_position: None,
    }];

    let events = store.load_events(&filters).await.unwrap();

    assert_eq!(events.len(), 2);
    // Events should be ordered by position
    assert!(events[0].position() < events[1].position());
}

#[tokio::test]
async fn metadata_is_preserved() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("special-user-123");

    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("data")),
            &metadata,
        )
        .await
        .unwrap();

    let filters = vec![EventFilter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let events = store.load_events(&filters).await.unwrap();

    assert_eq!(events[0].metadata().user_id, "special-user-123");
}

// =============================================================================
// Tests for appending at any version
// =============================================================================

#[tokio::test]
async fn append_at_any_version_creates_a_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let events = NonEmpty::singleton(test_event("data"));
    let metadata = test_metadata("user1");

    let result = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Any,
            events,
            &metadata,
        )
        .await
        .unwrap();

    assert!(result.last_position > 0);
}

#[tokio::test]
async fn append_at_any_version_adds_to_an_existing_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // First commit
    let first = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Any,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Second commit (no version check - should succeed)
    let second = store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Any,
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await
        .unwrap();

    assert!(second.last_position > first.last_position);

    // Both events should be in the stream
    let filters = vec![EventFilter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let events = store.load_events(&filters).await.unwrap();
    assert_eq!(events.len(), 2);
}

// =============================================================================
// Tests for decode_event
// =============================================================================

#[tokio::test]
async fn decode_event_deserializes_stored_event() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let original_event = test_event("test data for decode");
    let metadata = test_metadata("user1");

    store
        .append(
            "test.aggregate",
            &id,
            ExpectedVersion::Any,
            NonEmpty::singleton(original_event.clone()),
            &metadata,
        )
        .await
        .unwrap();

    // Load and decode the event
    let filters = vec![EventFilter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let stored = store.load_events(&filters).await.unwrap();

    let decoded: TestEvent = store.decode_event(&stored[0]).unwrap();
    assert_eq!(decoded, original_event);
}

#[tokio::test]
async fn non_uuid_newtype_id_round_trips() {
    let db = TestDb::new().await;
    let store: Store<Sku, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Sku("WIDGET-001".to_string());
    let metadata = test_metadata("user1");

    store
        .append(
            "catalog.product",
            &id,
            ExpectedVersion::NoStream,
            NonEmpty::singleton(test_event("listed")),
            &metadata,
        )
        .await
        .unwrap();

    // And the id decodes back out of the TEXT column unchanged.
    let filters = vec![EventFilter::for_aggregate(
        "test-event",
        "catalog.product",
        id.clone(),
    )];
    let events = store.load_events(&filters).await.unwrap();

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].aggregate_id(), &id);
}

/// An unchecked commit that waits behind another writer must take a position
/// after that writer's, or the stream's version would move backwards and every
/// later optimistic commit would conflict.
#[tokio::test]
async fn unchecked_commit_draws_positions_after_locking_the_stream() {
    const KIND: &str = "test.aggregate";
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");
    let event = || NonEmpty::singleton(test_event("data"));
    store
        .append(KIND, &id, ExpectedVersion::Any, event(), &metadata)
        .await
        .unwrap();

    // Another writer holds the stream...
    let mut first = db.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM es_streams FOR UPDATE")
        .execute(&mut *first)
        .await
        .unwrap();

    // ...while an unchecked commit queues behind it...
    let second = tokio::spawn({
        let (store, metadata) = (store.clone(), metadata.clone());
        async move {
            store
                .append(KIND, &id, ExpectedVersion::Any, event(), &metadata)
                .await
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_locks WHERE NOT granted")
            .fetch_one(&db.pool)
            .await
            .unwrap()
            == 0
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("second commit blocks on the stream lock");

    // ...and only then writes its event.
    let first_position: i64 = sqlx::query_scalar(
        "WITH e AS (INSERT INTO es_events (aggregate_kind, aggregate_id, event_kind, data, \
         metadata) SELECT aggregate_kind, aggregate_id, event_kind, data, metadata FROM es_events \
         RETURNING position) UPDATE es_streams SET last_position = e.position FROM e RETURNING \
         last_position",
    )
    .fetch_one(&mut *first)
    .await
    .unwrap();
    first.commit().await.unwrap();

    let second_position = second.await.unwrap().unwrap().last_position;
    assert!(second_position > first_position);
    store
        .append(
            KIND,
            &id,
            ExpectedVersion::Exact(second_position),
            event(),
            &metadata,
        )
        .await
        .unwrap();
}
