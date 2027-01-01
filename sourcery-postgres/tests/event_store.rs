//! Integration tests for the `PostgreSQL` event store.
//!
//! These tests require Docker to be running and will spin up a `PostgreSQL`
//! container using testcontainers.

use std::time::Duration;

use nonempty::NonEmpty;
use serde::{Deserialize, Serialize};
use sourcery_core::{
    event::{self, DomainEvent, Store as _},
    projection::{self, ApplyProjection, EventContext, Filters, Projection},
    repository::Repository,
    subscription::{Delivery, Store as _},
};
use sourcery_postgres::{Store, snapshot};
use sqlx::{
    PgPool, SqlSafeStr,
    migrate::{Migration, MigrationType, Migrator},
};
use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;
use tokio_stream::StreamExt;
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
    type Err = !;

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

type StoredEvent = event::Envelope<Uuid, i64, serde_json::Value, TestMetadata>;

/// Load every matching event.
async fn load<Id: Sync>(
    store: &Store<Id, TestMetadata>,
    filters: &[event::Filter<Id, i64>],
) -> Vec<event::Envelope<Id, i64, serde_json::Value, TestMetadata>>
where
    Store<Id, TestMetadata>: event::Store<
            Id = Id,
            Position = i64,
            Data = serde_json::Value,
            Metadata = TestMetadata,
            Error = sourcery_postgres::Error,
        >,
{
    store
        .load_events(filters)
        .collect::<Result<_, _>>()
        .await
        .unwrap()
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

    // Tables from before `migrate` kept a record.
    sqlx::query("DROP TABLE es_events_migrations")
        .execute(&db.pool)
        .await
        .unwrap();
    store.migrate().await.unwrap();
}

/// Whether they fail depends on timing, so this tries several times.
#[tokio::test]
async fn migrate_can_run_concurrently() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());

    for _ in 0..10 {
        let migrations: Vec<_> = (0..6)
            .map(|_| {
                let store = store.clone();
                tokio::spawn(async move { store.migrate().await })
            })
            .collect();
        for migration in migrations {
            migration.await.unwrap().unwrap();
        }
        sqlx::query("DROP TABLE es_events, es_streams, es_events_migrations")
            .execute(&db.pool)
            .await
            .unwrap();
    }
}

/// Both have a version 1, and would reject each other's if they shared a table.
#[tokio::test]
async fn migrate_is_separate_from_the_applications_migrations() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    let sql = "CREATE TABLE customers (id BIGINT PRIMARY KEY)";
    let application = Migrator::with_migrations(vec![Migration::new(
        1,
        "customers".into(),
        MigrationType::Simple,
        sql.into_sql_str(),
        false,
    )]);

    for _ in 0..2 {
        application.run(&db.pool).await.unwrap();
        store.migrate().await.unwrap();
        snapshot::migrate(&db.pool).await.unwrap();
    }
}

/// `sqlx` doesn't release its lock after a failure.
#[tokio::test]
async fn a_failed_migration_does_not_block_others() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    sqlx::query("UPDATE es_events_migrations SET checksum = ''")
        .execute(&db.pool)
        .await
        .unwrap();

    let other_pool = PgPool::connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let other: Store<Uuid, TestMetadata> = Store::new(other_pool);
    for store in [store, other] {
        let result = tokio::time::timeout(Duration::from_secs(10), store.migrate()).await;
        let error = result.expect("the lock wasn't released").unwrap_err();
        assert!(matches!(error, sqlx::Error::Migrate(_)), "{error}");
    }
}

#[tokio::test]
async fn stream_version_returns_none_for_new_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let version = store.stream_version("test.aggregate", &id).await.unwrap();

    assert!(version.is_none());
}

#[tokio::test]
async fn commit_events_optimistic_new_creates_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let events = NonEmpty::singleton(test_event("data"));
    let metadata = test_metadata("user1");

    let result = store
        .commit_events_optimistic("test.aggregate", &id, None, events, &metadata)
        .await
        .unwrap();

    assert!(result.last_position > 0);

    // Stream version should now be set
    let version = store.stream_version("test.aggregate", &id).await.unwrap();
    assert_eq!(version, Some(result.last_position));
}

#[tokio::test]
async fn commit_events_optimistic_new_fails_for_existing_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // First commit succeeds
    let first = store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("data")),
            &metadata,
        )
        .await
        .unwrap();

    // Second commit expecting new stream should fail
    let result = store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("data")),
            &metadata,
        )
        .await;

    let Err(event::OptimisticCommitError::Conflict(conflict)) = result else {
        panic!("expected a conflict, got {result:?}");
    };
    assert_eq!(conflict.expected, None);
    assert_eq!(conflict.actual, Some(first.last_position));
}

#[tokio::test]
async fn commit_events_optimistic_with_expected_version_succeeds() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // Create stream
    let first = store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Commit with correct expected version
    let second = store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            Some(first.last_position),
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await
        .unwrap();

    assert!(second.last_position > first.last_position);
}

#[tokio::test]
async fn commit_events_optimistic_with_wrong_expected_version_fails() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // Create stream
    store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Commit with wrong expected version
    let result = store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            Some(999), // Wrong version
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await;

    assert!(result.is_err());
}

#[tokio::test]
async fn load_events_returns_stored_events() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("created data")),
            &metadata,
        )
        .await
        .unwrap();

    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];

    let events = load(&store, &filters).await;

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "test-event");
    assert_eq!(events[0].aggregate_id, id);
}

#[tokio::test]
async fn load_events_deduplicates_events_matched_by_multiple_filters() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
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
        event::Filter::for_event("test-event"),
        event::Filter::for_aggregate("test-event", "test.aggregate", id),
    ];

    let events = load(&store, &filters).await;

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].aggregate_id, id);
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
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Commit second event
    store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            Some(first.last_position),
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await
        .unwrap();

    // Load only events after the first position
    let filters = vec![
        event::Filter::for_aggregate("test-event", "test.aggregate", id).after(first.last_position),
    ];

    let events = load(&store, &filters).await;

    assert_eq!(events.len(), 1);
}

/// An event of another kind, in the same stream as [`TestEvent`].
#[derive(Clone, Debug, Serialize, Deserialize)]
struct OtherEvent;

impl DomainEvent for OtherEvent {
    const KIND: &'static str = "other-event";
}

#[tokio::test]
async fn stream_filter_loads_every_kind_from_one_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let (id, other_id) = (Uuid::new_v4(), Uuid::new_v4());
    let metadata = test_metadata("user1");

    let first = store
        .commit_events(
            "test.aggregate",
            &id,
            NonEmpty::singleton(test_event("a")),
            &metadata,
        )
        .await
        .unwrap();
    let last = store
        .commit_events(
            "test.aggregate",
            &id,
            NonEmpty::singleton(OtherEvent),
            &metadata,
        )
        .await
        .unwrap();
    // Another aggregate, and another kind of aggregate with the same ID.
    store
        .commit_events(
            "test.aggregate",
            &other_id,
            NonEmpty::singleton(OtherEvent),
            &metadata,
        )
        .await
        .unwrap();
    store
        .commit_events(
            "test.other",
            &id,
            NonEmpty::singleton(OtherEvent),
            &metadata,
        )
        .await
        .unwrap();

    let filter = event::Filter::for_stream("test.aggregate", id);
    let expected = [first.last_position, last.last_position];

    let loaded = load(&store, std::slice::from_ref(&filter)).await;
    let positions: Vec<_> = loaded.iter().map(|event| event.position).collect();
    assert_eq!(positions, expected);

    // Subscriptions and projections build their queries separately.
    let positions: Vec<_> = store
        .load_range(std::slice::from_ref(&filter), None, None)
        .map(|event| event.unwrap().position)
        .collect()
        .await;
    assert_eq!(positions, expected);

    let loaded = load(&store, &[filter.after(first.last_position)]).await;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].kind, OtherEvent::KIND);
}

#[tokio::test]
async fn commit_multiple_events_atomically() {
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
        .commit_events_optimistic("test.aggregate", &id, None, events, &metadata)
        .await
        .unwrap();

    // Load all events
    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let loaded = load(&store, &filters).await;

    assert_eq!(loaded.len(), 3);

    // Positions should be monotonically increasing
    assert!(loaded[0].position < loaded[1].position);
    assert!(loaded[1].position < loaded[2].position);
    assert_eq!(loaded[2].position, result.last_position);
}

#[tokio::test]
async fn every_event_has_its_own_lasting_id() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let events = NonEmpty::from_vec(vec![test_event("same"), test_event("same")]).unwrap();
    store
        .commit_events(
            "test-aggregate",
            &Uuid::new_v4(),
            events,
            &test_metadata("user1"),
        )
        .await
        .unwrap();

    let filters = [event::Filter::for_event(TestEvent::KIND)];
    let ids = async || {
        let events = load(&store, &filters).await;
        events.iter().map(|event| event.id).collect::<Vec<_>>()
    };
    let first = ids().await;
    assert_eq!(first.len(), 2);
    assert_ne!(first[0], first[1]);
    assert_eq!(first, ids().await);

    // Subscriptions deliver the same IDs.
    let delivered: Vec<_> = store
        .subscribe(&filters, None)
        .filter_map(|item| match item.unwrap() {
            Delivery::Event(delivery) => Some(delivery.event.id),
            Delivery::Frontier(_) => None,
        })
        .take(2)
        .collect()
        .await;
    assert_eq!(first, delivered);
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
        .commit_events_optimistic(
            "test.aggregate",
            &id1,
            None,
            NonEmpty::singleton(test_event("stream1-first")),
            &metadata,
        )
        .await
        .unwrap();

    store
        .commit_events_optimistic(
            "test.aggregate",
            &id2,
            None,
            NonEmpty::singleton(test_event("stream2-first")),
            &test_metadata("user2"),
        )
        .await
        .unwrap();

    // Load all events (across both streams)
    let filters = vec![event::Filter {
        event_kind: Some("test-event".to_string()),
        aggregate_kind: Some("test.aggregate".to_string()),
        aggregate_id: None,
        after_position: None,
    }];

    let events = load(&store, &filters).await;

    assert_eq!(events.len(), 2);
    // Events should be ordered by position
    assert!(events[0].position < events[1].position);
}

#[tokio::test]
async fn metadata_is_preserved() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("special-user-123");

    store
        .commit_events_optimistic(
            "test.aggregate",
            &id,
            None,
            NonEmpty::singleton(test_event("data")),
            &metadata,
        )
        .await
        .unwrap();

    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let events = load(&store, &filters).await;

    assert_eq!(events[0].metadata.user_id, "special-user-123");
}

// =============================================================================
// Tests for commit_events (unchecked / last-writer-wins)
// =============================================================================

#[tokio::test]
async fn commit_events_creates_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let events = NonEmpty::singleton(test_event("data"));
    let metadata = test_metadata("user1");

    let result = store
        .commit_events("test.aggregate", &id, events, &metadata)
        .await
        .unwrap();

    assert!(result.last_position > 0);

    // Stream version should now be set
    let version = store.stream_version("test.aggregate", &id).await.unwrap();
    assert_eq!(version, Some(result.last_position));
}

#[tokio::test]
async fn commit_events_appends_to_existing_stream() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let metadata = test_metadata("user1");

    // First commit
    let first = store
        .commit_events(
            "test.aggregate",
            &id,
            NonEmpty::singleton(test_event("first")),
            &metadata,
        )
        .await
        .unwrap();

    // Second commit (no version check - should succeed)
    let second = store
        .commit_events(
            "test.aggregate",
            &id,
            NonEmpty::singleton(test_event("second")),
            &metadata,
        )
        .await
        .unwrap();

    assert!(second.last_position > first.last_position);

    // Both events should be in the stream
    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let events = load(&store, &filters).await;
    assert_eq!(events.len(), 2);
}

#[tokio::test]
async fn commit_events_multiple_events_atomically() {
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
        .commit_events("test.aggregate", &id, events, &metadata)
        .await
        .unwrap();

    // Load all events
    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let loaded = load(&store, &filters).await;

    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded[2].position, result.last_position);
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
        .commit_events(
            "test.aggregate",
            &id,
            NonEmpty::singleton(original_event.clone()),
            &metadata,
        )
        .await
        .unwrap();

    // Load and decode the event
    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "test.aggregate",
        id,
    )];
    let stored = load(&store, &filters).await;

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

    let committed = store
        .commit_events_optimistic(
            "catalog.product",
            &id,
            None,
            NonEmpty::singleton(test_event("listed")),
            &metadata,
        )
        .await
        .unwrap();

    // The stream is keyed by the newtype id.
    let version = store.stream_version("catalog.product", &id).await.unwrap();
    assert_eq!(version, Some(committed.last_position));

    // And the id decodes back out of the TEXT column unchanged.
    let filters = vec![event::Filter::for_aggregate(
        "test-event",
        "catalog.product",
        id.clone(),
    )];
    let events = load(&store, &filters).await;

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].aggregate_id, id);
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
        .commit_events(KIND, &id, event(), &metadata)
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
        async move { store.commit_events(KIND, &id, event(), &metadata).await }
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
        .commit_events_optimistic(KIND, &id, Some(second_position), event(), &metadata)
        .await
        .unwrap();
}

/// Commit `count` events in one go, spread over ten streams.
async fn insert_events(executor: impl sqlx::PgExecutor<'_>, count: i32) {
    sqlx::query(
        r#"INSERT INTO es_events (aggregate_kind, aggregate_id, event_kind, data, metadata)
           SELECT 'test.aggregate', md5((g % 10)::text)::uuid, 'test-event',
                  jsonb_build_object('data', g::text), '{"user_id": "u"}'
           FROM generate_series(1, $1) g"#,
    )
    .bind(count)
    .execute(executor)
    .await
    .unwrap();
}

/// Positions become visible in a different order from the one they were
/// assigned in, so a load that read in pages could see an event but miss an
/// earlier one.
#[tokio::test]
async fn load_ignores_events_committed_while_it_runs() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let filters = [event::Filter::for_event(TestEvent::KIND)];

    // A slow writer takes a position in the middle of the others.
    insert_events(&db.pool, 5_000).await;
    let mut slow = db.pool.begin().await.unwrap();
    insert_events(&mut *slow, 1).await;
    insert_events(&db.pool, 5_000).await;

    let mut events = std::pin::pin!(store.load_events(&filters));
    let mut loaded: Vec<StoredEvent> = vec![events.next().await.unwrap().unwrap()];
    slow.commit().await.unwrap();
    insert_events(&db.pool, 1).await;
    while let Some(event) = events.next().await {
        loaded.push(event.unwrap());
    }

    let positions = |events: &[StoredEvent]| events.iter().map(|e| e.position).collect::<Vec<_>>();
    let expected: Vec<i64> = (1..=5_000).chain(5_002..=10_001).collect();
    assert_eq!(positions(&loaded), expected);

    // The next load sees both.
    let expected: Vec<i64> = (1..=10_002).collect();
    assert_eq!(positions(&load(&store, &filters).await), expected);
}

#[derive(Debug, Default)]
struct Count(usize);

impl Projection for Count {
    type AggregateId = Uuid;
    type InstanceId = ();
    type Metadata = TestMetadata;

    const KIND: &'static str = "count";

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> Filters<S, Self>
    where
        S: event::Store<Id = Uuid, Metadata = TestMetadata>,
    {
        Filters::new().event::<TestEvent>()
    }
}

impl ApplyProjection<TestEvent> for Count {
    fn apply_projection(&mut self, _: EventContext<'_, Uuid, TestMetadata>, _: &TestEvent) {
        self.0 += 1;
    }
}

/// Loads share their SQL, so a plan that Postgres settled on for common event
/// kinds could be used for rare ones, and read the whole table. Statements that
/// aren't kept are planned each time.
#[tokio::test]
async fn loads_do_not_reuse_a_query_plan() {
    let db = TestDb::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let store: Store<Uuid, TestMetadata> = Store::new(pool.clone());
    store.migrate().await.unwrap();

    let filters = [event::Filter::for_event("a"), event::Filter::for_event("b")];
    let loaded = store.load_events(&filters).collect::<Vec<_>>().await;
    assert!(loaded.is_empty());
    let loaded = store
        .load_range(&filters, None, None)
        .collect::<Vec<_>>()
        .await;
    assert!(loaded.is_empty());

    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT statement FROM pg_prepared_statements WHERE statement LIKE 'SELECT event_id%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(kept, [""; 0]);
}

/// Giving up part-way through must also leave the connection fit for reuse, so
/// the pool here has only one.
#[tokio::test]
async fn an_error_part_way_through_a_load_is_returned() {
    let db = TestDb::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let store: Store<Uuid, TestMetadata> = Store::new(pool.clone());
    store.migrate().await.unwrap();
    let repo = Repository::new(store);
    insert_events(&pool, 10_000).await;

    // The store can't read this event...
    let break_event = "UPDATE es_events SET metadata = '{}' WHERE position = 5000";
    sqlx::query(break_event).execute(&pool).await.unwrap();
    let error = repo.load_projection::<Count>(&()).await.unwrap_err();
    assert!(matches!(error, projection::Error::Store(_)), "{error}");

    // ...and the projection can't decode this one.
    let break_event =
        r#"UPDATE es_events SET metadata = '{"user_id": "u"}', data = '{}' WHERE position = 5000"#;
    sqlx::query(break_event).execute(&pool).await.unwrap();
    let error = repo.load_projection::<Count>(&()).await.unwrap_err();
    assert!(
        matches!(error, projection::Error::EventDecode(_)),
        "{error}"
    );

    let repair_event = r#"UPDATE es_events SET data = '{"data": "x"}' WHERE position = 5000"#;
    sqlx::query(repair_event).execute(&pool).await.unwrap();
    let count = repo.load_projection::<Count>(&()).await.unwrap();
    assert_eq!(count.0, 10_000);
}
