//! Integration tests for the `PostgreSQL` push-based subscription.
//!
//! These tests require Docker; they spin up a `PostgreSQL` container via
//! testcontainers.

use std::{pin::pin, time::Duration};

use nonempty::NonEmpty;
use serde::{Deserialize, Serialize};
use sourcery_core::{
    event::{self, DomainEvent, Store as _},
    projection::{ApplyProjection, EventContext, Filters, Projection, SnapshotId},
    reactor::{self, React, Reactor},
    repository::Repository,
    snapshot::{Policy, Snapshot, Store as _},
    subscription::{Checkpointed, Delivery, Store as _},
};
use sourcery_postgres::{Store, snapshot, subscription::Checkpoint};
use sqlx::PgPool;
use testcontainers::{ContainerAsync, ImageExt, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;
use tokio::time::timeout;
use tokio_stream::StreamExt;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct TestMetadata {
    user_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct TestEvent {
    data: String,
}

impl DomainEvent for TestEvent {
    const KIND: &'static str = "test-event";
}

struct TestDb {
    _container: ContainerAsync<Postgres>,
    pool: PgPool,
}

impl TestDb {
    async fn new() -> Self {
        let container = Postgres::default()
            .with_tag("17")
            .with_cmd(["-c", "fsync=off", "-c", "max_prepared_transactions=1"])
            .start()
            .await
            .unwrap();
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

fn metadata() -> TestMetadata {
    TestMetadata {
        user_id: "u".to_string(),
    }
}

fn event_filters() -> [event::Filter<Uuid, i64>; 1] {
    [event::Filter::for_event(TestEvent::KIND)]
}

/// Await the next matching event within 5s, skipping [`Delivery::Frontier`]
/// global-progress markers (which carry no event).
async fn next_event<S>(stream: &mut S) -> Checkpointed<Store<Uuid, TestMetadata>>
where
    S: tokio_stream::Stream<
            Item = Result<Delivery<Store<Uuid, TestMetadata>>, sourcery_postgres::Error>,
        > + Unpin,
{
    loop {
        match timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("event within timeout")
            .expect("stream yielded an item")
            .expect("item is ok")
        {
            Delivery::Event(event) => return event,
            Delivery::Frontier(_) => {}
        }
    }
}

/// Poll for up to `within` for a matching event, skipping frontier markers.
/// Returns `true` if no event arrived in the window (frontiers are allowed).
async fn no_event_within<S>(stream: &mut S, within: Duration) -> bool
where
    S: tokio_stream::Stream<
            Item = Result<Delivery<Store<Uuid, TestMetadata>>, sourcery_postgres::Error>,
        > + Unpin,
{
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Err(_) => return true,
            Ok(item) => match item.expect("stream item").expect("ok item") {
                Delivery::Event(_) => return false,
                Delivery::Frontier(_) => {}
            },
        }
    }
}

/// Insert one event directly, returning its position. Used to construct
/// precise concurrency scenarios that `commit_events` (which commits
/// immediately) cannot express.
async fn raw_insert<'c>(
    executor: impl sqlx::PgExecutor<'c>,
    aggregate_id: Uuid,
    data: &str,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO es_events (aggregate_kind, aggregate_id, event_kind, data, metadata) VALUES \
         ($1, $2, $3, $4, $5) RETURNING position",
    )
    .bind("test.agg")
    .bind(aggregate_id.to_string())
    .bind(TestEvent::KIND)
    .bind(sqlx::types::Json(serde_json::json!({ "data": data })))
    .bind(sqlx::types::Json(metadata()))
    .fetch_one(executor)
    .await
    .unwrap()
}

#[tokio::test]
async fn subscription_catches_up_then_streams_live() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();

    // Two events committed before subscribing (the catch-up set).
    for data in ["a", "b"] {
        store
            .commit_events(
                "test.agg",
                &id,
                NonEmpty::singleton(TestEvent {
                    data: data.to_string(),
                }),
                &metadata(),
            )
            .await
            .unwrap();
    }

    let filters = event_filters();
    let mut stream = pin!(store.subscribe(&filters, None));

    let first = next_event(&mut stream).await;
    let second = next_event(&mut stream).await;
    assert!(first.checkpoint < second.checkpoint);

    // A live commit is delivered (NOTIFY wakes the subscriber).
    store
        .commit_events(
            "test.agg",
            &id,
            NonEmpty::singleton(TestEvent {
                data: "c".to_string(),
            }),
            &metadata(),
        )
        .await
        .unwrap();

    let third = next_event(&mut stream).await;
    assert!(second.checkpoint < third.checkpoint);
}

/// The core regression test for the problem described in `boundary`.
///
/// Transaction A takes a low position and stays open while transaction B
/// commits a higher one. Delivering B straight away would mean skipping A.
#[tokio::test]
async fn in_flight_transaction_gap_is_not_skipped() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();

    // A takes a low position first, then stays open.
    let mut tx_a = db.pool.begin().await.unwrap();
    let pos_a = raw_insert(&mut *tx_a, id, "A").await;

    // B starts later, takes a higher position, and commits.
    let mut tx_b = db.pool.begin().await.unwrap();
    let pos_b = raw_insert(&mut *tx_b, id, "B").await;
    tx_b.commit().await.unwrap();

    assert!(pos_a < pos_b, "A must have the lower position");

    let filters = event_filters();
    let mut stream = pin!(store.subscribe(&filters, None));

    // While A is running, B is held back even though it is committed.
    assert!(
        no_event_within(&mut stream, Duration::from_millis(900)).await,
        "B must not be delivered while A is in-flight"
    );

    // Once A has ended, both are delivered, in the order of their positions.
    tx_a.commit().await.unwrap();

    let first = next_event(&mut stream).await;
    let second = next_event(&mut stream).await;

    assert_eq!(
        first.event.position, pos_a,
        "A delivered first, not skipped"
    );
    assert_eq!(second.event.position, pos_b, "B delivered after A");
    assert!(first.checkpoint < second.checkpoint);
}

#[tokio::test]
async fn subscription_resumes_from_checkpoint() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    for data in ["a", "b", "c"] {
        store
            .commit_events(
                "test.agg",
                &id,
                NonEmpty::singleton(TestEvent {
                    data: data.to_string(),
                }),
                &metadata(),
            )
            .await
            .unwrap();
    }

    let filters = event_filters();

    // Consume the first event, remember its checkpoint, drop the stream.
    let checkpoint = {
        let mut stream = pin!(store.subscribe(&filters, None));
        next_event(&mut stream).await.checkpoint
    };

    // Resuming from that checkpoint must skip the already-seen event.
    let mut resumed = pin!(store.subscribe(&filters, Some(checkpoint)));
    let next = next_event(&mut resumed).await;
    assert!(next.checkpoint > checkpoint);
}

#[tokio::test]
async fn latest_matching_checkpoint_reports_latest() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let filters = event_filters();
    assert!(
        store
            .latest_matching_checkpoint(&filters)
            .await
            .unwrap()
            .is_none()
    );

    let id = Uuid::new_v4();
    store
        .commit_events(
            "test.agg",
            &id,
            NonEmpty::singleton(TestEvent {
                data: "a".to_string(),
            }),
            &metadata(),
        )
        .await
        .unwrap();

    assert!(
        store
            .latest_matching_checkpoint(&filters)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn commits_return_the_checkpoint_of_their_last_event() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let id = Uuid::new_v4();
    let event = |data: &str| TestEvent {
        data: data.to_string(),
    };

    let batch = NonEmpty::from_vec(vec![event("a"), event("b")]).unwrap();
    let first = store
        .commit_events("test.agg", &id, batch, &metadata())
        .await
        .unwrap();
    let second = store
        .commit_events_optimistic(
            "test.agg",
            &id,
            Some(first.last_position),
            NonEmpty::singleton(event("c")),
            &metadata(),
        )
        .await
        .unwrap();

    // They match what a subscription delivers for the same events.
    let mut stream = pin!(store.subscribe(&event_filters(), None));
    let _a = next_event(&mut stream).await;
    assert_eq!(first.checkpoint, next_event(&mut stream).await.checkpoint);
    assert_eq!(second.checkpoint, next_event(&mut stream).await.checkpoint);
}

#[tokio::test]
async fn a_later_checkpoint_is_never_replaced() {
    let db = TestDb::new().await;
    let events: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    events.migrate().await.unwrap();
    snapshot::migrate(&db.pool).await.unwrap();
    let mut checkpoints = Vec::new();
    for data in ["earlier", "later"] {
        raw_insert(&db.pool, Uuid::new_v4(), data).await;
        checkpoints.extend(events.latest_checkpoint().await.unwrap());
    }
    let [earlier, later] = checkpoints[..] else {
        panic!("{checkpoints:?}")
    };

    let store = snapshot::Store::new(db.pool.clone());
    let instance = "dashboard".to_string();
    for (position, data) in [(later, 42), (earlier, 7)] {
        let snapshot = Snapshot { position, data };
        store.save("report", &instance, snapshot).await.unwrap();

        let saved: Option<Snapshot<Checkpoint, i32>> =
            store.load("report", &instance).await.unwrap();
        let saved = saved.unwrap();
        assert_eq!((saved.position, saved.data), (later, 42));
    }
}

/// How many other sessions hold a transaction open.
async fn open_transactions(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE xact_start IS NOT NULL AND datname = \
         current_database() AND pid <> pg_backend_pid()",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Only transactions that write events can hold others back.
#[tokio::test]
async fn unrelated_transactions_hold_nothing_back() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    sqlx::query("CREATE TABLE unrelated (id INT)")
        .execute(&db.pool)
        .await
        .unwrap();

    let mut writes_elsewhere = db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO unrelated VALUES (1)")
        .execute(&mut *writes_elsewhere)
        .await
        .unwrap();
    let mut reads_events = db.pool.begin().await.unwrap();
    sqlx::query("SELECT * FROM es_events")
        .fetch_all(&mut *reads_events)
        .await
        .unwrap();

    let position = raw_insert(&db.pool, Uuid::new_v4(), "event").await;
    assert_eq!(load(&store).await, (names(["event"]), vec![]));
    let mut stream = pin!(store.subscribe(&event_filters(), None));
    assert_eq!(next_event(&mut stream).await.event.position, position);
    assert_eq!(open_transactions(&db.pool).await, 2);
}

/// Nothing announces a rollback, so subscriptions must notice by themselves.
#[tokio::test]
async fn a_rollback_releases_the_events_it_held_back() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let mut rolled_back = db.pool.begin().await.unwrap();
    raw_insert(&mut *rolled_back, Uuid::new_v4(), "rolled back").await;
    let position = raw_insert(&db.pool, Uuid::new_v4(), "committed").await;

    let mut stream = pin!(store.subscribe(&event_filters(), None));
    assert!(no_event_within(&mut stream, Duration::from_millis(500)).await);
    rolled_back.rollback().await.unwrap();
    assert_eq!(next_event(&mut stream).await.event.position, position);
}

/// A prepared transaction no longer has a session, but can still commit events.
#[tokio::test]
async fn a_prepared_transaction_is_waited_for() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let mut connection = db.pool.acquire().await.unwrap();
    let run = async |connection: &mut sqlx::PgConnection, sql: &'static str| {
        sqlx::raw_sql(sql).execute(connection).await.unwrap();
    };
    run(&mut connection, "BEGIN").await;
    let first = raw_insert(&mut *connection, Uuid::new_v4(), "prepared").await;
    let second = raw_insert(&db.pool, Uuid::new_v4(), "committed").await;

    let mut stream = pin!(store.subscribe(&event_filters(), None));
    assert!(no_event_within(&mut stream, Duration::from_millis(300)).await);
    run(&mut connection, "PREPARE TRANSACTION 'test'").await;
    assert!(no_event_within(&mut stream, Duration::from_millis(500)).await);

    run(&mut connection, "COMMIT PREPARED 'test'").await;
    for expected in [first, second] {
        assert_eq!(next_event(&mut stream).await.event.position, expected);
    }
}

/// Writers that overlap, dawdle and roll back, so that positions are committed
/// far out of order.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_writers_never_cause_a_skip() {
    const WRITERS: u32 = 16;
    const COMMITS: u64 = 150;

    let db = TestDb::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(WRITERS + 4)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let store: Store<Uuid, TestMetadata> = Store::new(pool.clone());
    store.migrate().await.unwrap();

    let mut writers = tokio::task::JoinSet::new();
    for writer in 0..u64::from(WRITERS) {
        let pool = pool.clone();
        writers.spawn(async move {
            for n in 0..COMMITS {
                let mut tx = pool.begin().await.unwrap();
                raw_insert(&mut *tx, Uuid::new_v4(), "first").await;
                // Spreads the delays between 0 and 6 ms.
                tokio::time::sleep(Duration::from_millis((writer * 5 + n * 3) % 7)).await;
                raw_insert(&mut *tx, Uuid::new_v4(), "second").await;
                if (writer + n) % 5 == 0 {
                    tx.rollback().await.unwrap();
                } else {
                    tx.commit().await.unwrap();
                }
            }
        });
    }

    let committed = u64::from(WRITERS) * COMMITS * 2 * 4 / 5;
    let mut stream = pin!(store.subscribe(&event_filters(), None));
    let mut delivered = Vec::new();
    while (delivered.len() as u64) < committed {
        delivered.push(next_event(&mut stream).await.event.position);
    }
    writers.join_all().await;

    let stored: Vec<i64> = sqlx::query_scalar("SELECT position FROM es_events ORDER BY position")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(delivered, stored);
}

/// A pool that finds what `sql` creates in the schema `fake` before the
/// built-in functions and views.
async fn pool_with_fakes(db: &TestDb, sql: &'static str) -> PgPool {
    sqlx::query("CREATE SCHEMA fake")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::raw_sql(sql).execute(&db.pool).await.unwrap();
    let options = (*db.pool.connect_options()).clone();
    PgPool::connect_with(options.options([("search_path", "fake,pg_catalog,public")]))
        .await
        .unwrap()
}

/// If the writers were listed before looking for the latest event, one could
/// start in between and be missed.
#[tokio::test]
async fn a_writer_that_starts_during_an_observation_is_not_missed() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    // Leaves plenty of time after listing the locks.
    let pool = pool_with_fakes(
        &db,
        "CREATE FUNCTION fake.slow_locks() RETURNS SETOF pg_catalog.pg_locks LANGUAGE plpgsql AS \
         'BEGIN RETURN QUERY SELECT * FROM pg_catalog.pg_locks; PERFORM pg_sleep(0.5); END'; \
         CREATE VIEW fake.pg_locks AS SELECT * FROM fake.slow_locks()",
    );
    let store: Store<Uuid, TestMetadata> = Store::new(pool.await);

    let mut stream = pin!(store.subscribe(&event_filters(), None));
    let (delivered, expected) = tokio::join!(next_event(&mut stream), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut slow = db.pool.begin().await.unwrap();
        let first = raw_insert(&mut *slow, Uuid::new_v4(), "slow").await;
        let second = raw_insert(&db.pool, Uuid::new_v4(), "fast").await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        slow.commit().await.unwrap();
        [first, second]
    });
    let delivered = [delivered, next_event(&mut stream).await];
    assert_eq!(delivered.map(|item| item.event.position), expected);
}

/// Pretends that the server is a replica for as long as the table `replica` has
/// a row.
async fn store_with_fake_replica(db: &TestDb) -> Store<Uuid, TestMetadata> {
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let pool = pool_with_fakes(
        db,
        "CREATE TABLE replica (); CREATE FUNCTION fake.pg_is_in_recovery() RETURNS BOOLEAN \
         LANGUAGE sql AS 'SELECT EXISTS (SELECT FROM public.replica)'",
    );
    Store::new(pool.await)
}

/// A replica doesn't know which transactions are writing on the primary.
#[tokio::test]
async fn subscribing_to_a_replica_is_an_error() {
    let db = TestDb::new().await;
    let store = store_with_fake_replica(&db).await;
    raw_insert(&db.pool, Uuid::new_v4(), "event").await;
    sqlx::query("INSERT INTO replica DEFAULT VALUES")
        .execute(&db.pool)
        .await
        .unwrap();

    let mut stream = pin!(store.subscribe(&event_filters(), None));
    let error = stream.next().await.unwrap().err();
    assert!(
        matches!(error, Some(sourcery_postgres::Error::ReadReplica)),
        "{error:?}"
    );
    // It may not have every event up to a frontier that the primary returned.
    let frontier = store.latest_checkpoint().await.unwrap();
    let filters = event_filters();
    let mut events = pin!(store.load_range(&filters, None, frontier.as_ref()));
    let error = events.next().await.unwrap().err();
    assert!(
        matches!(error, Some(sourcery_postgres::Error::ReadReplica)),
        "{error:?}"
    );
    // Loading still works. There's just nothing to put in a snapshot.
    assert_eq!(load(&store).await, (vec![], names(["event"])));
}

#[tokio::test]
async fn a_subscription_waits_while_its_server_is_a_replica() {
    let db = TestDb::new().await;
    let store = store_with_fake_replica(&db).await;
    raw_insert(&db.pool, Uuid::new_v4(), "before").await;

    let mut stream = pin!(store.subscribe(&event_filters(), None));
    next_event(&mut stream).await;

    sqlx::query("INSERT INTO replica DEFAULT VALUES")
        .execute(&db.pool)
        .await
        .unwrap();
    let during = raw_insert(&db.pool, Uuid::new_v4(), "during").await;
    assert!(no_event_within(&mut stream, Duration::from_millis(500)).await);

    sqlx::query("DELETE FROM replica")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(next_event(&mut stream).await.event.position, during);
}

/// Writers racing to create a stream must not take a position before they hold
/// its lock, or its events would be out of order.
#[tokio::test(flavor = "multi_thread")]
async fn racing_writers_keep_each_stream_in_order() {
    const STREAMS: usize = 300;
    const WRITERS: usize = 10;

    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    for _ in 0..STREAMS {
        let id = Uuid::new_v4();
        let mut writers = tokio::task::JoinSet::new();
        for _ in 0..WRITERS {
            let store = store.clone();
            writers.spawn(async move {
                let event = TestEvent {
                    data: String::new(),
                };
                store
                    .commit_events("test.agg", &id, NonEmpty::singleton(event), &metadata())
                    .await
                    .unwrap();
            });
        }
        writers.join_all().await;
    }

    let mut positions = std::collections::HashMap::new();
    let mut stream = pin!(store.subscribe(&event_filters(), None));
    for _ in 0..STREAMS * WRITERS {
        let event = next_event(&mut stream).await.event;
        let previous = positions.insert(event.aggregate_id, event.position);
        assert!(
            previous < Some(event.position),
            "stream delivered out of order"
        );
    }
}

/// Subscriptions must neither starve a small pool nor give up when it is
/// exhausted or its connections are lost.
#[tokio::test(flavor = "multi_thread")]
async fn subscriptions_survive_a_full_pool_and_lost_connections() {
    const POOL: u32 = 2;

    let db = TestDb::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(POOL)
        .acquire_timeout(Duration::from_millis(500))
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let store: Store<Uuid, TestMetadata> = Store::new(pool.clone());
    store.migrate().await.unwrap();

    // More subscriptions than connections.
    let received: Vec<_> = (0..4)
        .map(|_| {
            let store = store.clone();
            tokio::spawn(async move {
                let filters = event_filters();
                let mut stream = pin!(store.subscribe(&filters, None));
                timeout(Duration::from_secs(30), async {
                    loop {
                        if let Delivery::Event(event) = stream.next().await.unwrap().unwrap() {
                            return event.event.position;
                        }
                    }
                })
                .await
                .unwrap()
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The server drops every connection...
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = \
         current_database() AND pid <> pg_backend_pid()",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    // ...and then the pool is exhausted for longer than its timeout.
    let mut held = Vec::new();
    while held.len() < POOL as usize {
        held.extend(pool.acquire().await);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(held);

    let position = raw_insert(&db.pool, Uuid::new_v4(), "after the outage").await;
    for task in received {
        assert_eq!(task.await.unwrap(), position);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Seen(Vec<String>);

impl Projection for Seen {
    type AggregateId = Uuid;
    type InstanceId = ();
    type Metadata = TestMetadata;

    const KIND: &'static str = "seen";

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

impl ApplyProjection<TestEvent> for Seen {
    fn apply_projection(&mut self, _: EventContext<'_, Uuid, TestMetadata>, event: &TestEvent) {
        self.0.push(event.data.clone());
    }
}

/// A projection snapshot taken while a lower-positioned write is in flight must
/// not cause that write to be skipped once it commits.
#[tokio::test]
async fn projection_snapshot_does_not_skip_in_flight_event() {
    let db = TestDb::new().await;
    // The snapshot store shares this one connection, so the snapshot can't be
    // saved while the events are still being read.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let store: Store<Uuid, TestMetadata> = Store::new(pool.clone());
    store.migrate().await.unwrap();
    snapshot::migrate(&pool).await.unwrap();
    let snapshots = snapshot::Store::new(pool);
    let repo = Repository::new(store);

    raw_insert(&db.pool, Uuid::new_v4(), "settled").await;

    let id = SnapshotId::new::<Seen, Store<Uuid, TestMetadata>>(&());
    let load = async |policy, expected: &[&str], expected_snapshot: Option<&[&str]>| {
        let seen: Seen = repo
            .load_projection_with_snapshot(&(), &snapshots, policy)
            .await
            .unwrap();
        assert_eq!(seen.0, expected);
        let snapshot: Option<Snapshot<Checkpoint, Seen>> =
            snapshots.load(Seen::KIND, &id).await.unwrap();
        let snapshot = snapshot.map(|snapshot| snapshot.data.0);
        assert_eq!(
            snapshot.as_deref(),
            expected_snapshot
                .map(|names| names.iter().map(ToString::to_string).collect::<Vec<_>>())
                .as_deref()
        );
    };

    // Not due yet.
    load(Policy::Never, &["settled"], None).await;
    load(Policy::Every(2), &["settled"], None).await;
    load(Policy::Always, &["settled"], Some(&["settled"])).await;

    // A committed event is included even if an earlier one might still follow,
    // but it can't be in the snapshot.
    let mut slow = db.pool.begin().await.unwrap();
    raw_insert(&mut *slow, Uuid::new_v4(), "slow").await;
    raw_insert(&db.pool, Uuid::new_v4(), "fast").await;
    load(Policy::Always, &["settled", "fast"], Some(&["settled"])).await;

    slow.commit().await.unwrap();
    let all = ["settled", "slow", "fast"];
    load(Policy::Always, &all, Some(&all)).await;
}

/// Makes every observation see one writer, and never the same one twice.
const ALWAYS_ANOTHER_WRITER: &str =
    "CREATE SEQUENCE fake.looks; CREATE FUNCTION fake.look() RETURNS BIGINT LANGUAGE sql AS \
     'SELECT nextval(''fake.looks'')'; CREATE VIEW fake.pg_locks AS SELECT 'relation' AS \
     locktype, 'es_events'::regclass::oid AS relation, 1 AS pid, 'RowExclusiveLock' AS mode, true \
     AS granted, fake.look()::text AS virtualtransaction, (SELECT oid FROM pg_database WHERE \
     datname = current_database()) AS database";

#[tokio::test]
async fn the_frontier_waits_briefly_for_writers() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    assert_eq!(store.frontier().await.unwrap(), None);

    let mut slow = db.pool.begin().await.unwrap();
    raw_insert(&mut *slow, Uuid::new_v4(), "slow").await;
    raw_insert(&db.pool, Uuid::new_v4(), "fast").await;
    // It can't tell yet, but it doesn't wait until the end.
    let loaded = timeout(Duration::from_secs(5), load(&store));
    assert_eq!(loaded.await.unwrap(), (vec![], names(["fast"])));
    slow.commit().await.unwrap();

    // Whoever was writing the first time it looks is gone the second time.
    let pool = pool_with_fakes(&db, ALWAYS_ANOTHER_WRITER).await;
    let store: Store<Uuid, TestMetadata> = Store::new(pool);
    assert_eq!(load(&store).await, (names(["slow", "fast"]), vec![]));
}

/// A snapshot can be due when only some of the events are final.
#[tokio::test]
async fn events_after_the_frontier_are_loaded_but_left_out_of_the_snapshot() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    snapshot::migrate(&db.pool).await.unwrap();
    raw_insert(&db.pool, Uuid::new_v4(), "early").await;

    let pool = pool_with_fakes(&db, ALWAYS_ANOTHER_WRITER).await;
    // The second time it looks, another event is committed.
    sqlx::raw_sql(
        "CREATE OR REPLACE FUNCTION fake.look() RETURNS BIGINT LANGUAGE plpgsql AS 'DECLARE look \
         BIGINT := nextval(''fake.looks''); BEGIN IF look = 2 THEN INSERT INTO es_events \
         (aggregate_kind, aggregate_id, event_kind, data, metadata) SELECT aggregate_kind, \
         aggregate_id, event_kind, jsonb_set(data, ''{data}'', ''\"late\"''), metadata FROM \
         es_events; END IF; RETURN look; END'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let repo = Repository::new(Store::<Uuid, TestMetadata>::new(pool));

    let snapshots = snapshot::Store::new(db.pool.clone());
    let id = SnapshotId::new::<Seen, Store<Uuid, TestMetadata>>(&());
    for expected_snapshot in [vec!["early"], vec!["early", "late"]] {
        let seen: Seen = repo
            .load_projection_with_snapshot(&(), &snapshots, Policy::Always)
            .await
            .unwrap();
        assert_eq!(seen.0, ["early", "late"]);
        let snapshot: Option<Snapshot<Checkpoint, Seen>> =
            snapshots.load(Seen::KIND, &id).await.unwrap();
        assert_eq!(snapshot.unwrap().data.0, expected_snapshot);
    }
}

/// The events up to the frontier, and those after it.
async fn load(store: &Store<Uuid, TestMetadata>) -> (Vec<String>, Vec<String>) {
    let load = async |after: Option<&Checkpoint>, up_to: Option<&Checkpoint>| {
        store
            .load_range(&event_filters(), after, up_to)
            .map(|event| {
                store
                    .decode_event::<TestEvent>(&event.unwrap())
                    .unwrap()
                    .data
            })
            .collect()
            .await
    };
    match store.frontier().await.unwrap() {
        Some(frontier) => (
            load(None, Some(&frontier)).await,
            load(Some(&frontier), None).await,
        ),
        None => (vec![], load(None, None).await),
    }
}

fn names<const N: usize>(names: [&str; N]) -> Vec<String> {
    names.map(ToString::to_string).to_vec()
}

#[tokio::test]
async fn load_range_honours_filter_position() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let first = raw_insert(&db.pool, Uuid::new_v4(), "first").await;
    let second = raw_insert(&db.pool, Uuid::new_v4(), "second").await;

    let filters = event_filters().map(|filter| filter.after(first));
    let positions: Vec<i64> = store
        .load_range(&filters, None, None)
        .map(|event| event.unwrap().position)
        .collect()
        .await;
    assert_eq!(positions, [second]);
}

struct Ignore;

impl Reactor for Ignore {
    type AggregateId = Uuid;
    type InstanceId = ();
    type Metadata = TestMetadata;

    const KIND: &'static str = Seen::KIND;

    fn instance_id(&self) -> &() {
        &()
    }

    fn filters<S>((): &()) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = Uuid, Metadata = TestMetadata>,
    {
        reactor::Filters::new().event::<TestEvent>()
    }
}

impl React<TestEvent> for Ignore {
    fn react(
        &self,
        _: EventContext<'_, Uuid, TestMetadata>,
        _: &TestEvent,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        std::future::ready(Ok(()))
    }
}

/// One store type serves every use, with the position type inferred.
#[tokio::test]
async fn one_snapshot_store_type_serves_every_use() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let snapshots = snapshot::Store::new(db.pool.clone());
    snapshot::migrate(&db.pool).await.unwrap();
    let checkpoints = snapshot::Store::new(db.pool.clone());
    let position = raw_insert(&db.pool, Uuid::new_v4(), "event").await;
    let latest = store.latest_checkpoint().await.unwrap();

    let repo = Repository::new(store).with_snapshots(snapshots.clone(), Policy::Always);
    repo.subscribe::<Seen>(())
        .with_snapshots(checkpoints.clone(), Policy::Always)
        .start()
        .await
        .unwrap()
        .stop()
        .await
        .unwrap();
    let reactor = repo
        .react(Ignore)
        .with_checkpoints(snapshot::Store::new(db.pool.clone()), Policy::Always)
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();
    reactor.stop().await.unwrap();

    // An aggregate may share its kind and id with a projection.
    let aggregate = Snapshot {
        position,
        data: "aggregate",
    };
    let id = SnapshotId::new::<Seen, Store<Uuid, TestMetadata>>(&());
    snapshots.save(Seen::KIND, &id, aggregate).await.unwrap();

    let saved: Snapshot<_, Seen> = checkpoints.load(Seen::KIND, &id).await.unwrap().unwrap();
    assert_eq!(Some(saved.position), latest);
    assert_eq!(saved.data.0, ["event"]);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct OtherEvent;

impl DomainEvent for OtherEvent {
    const KIND: &'static str = "other-event";
}

/// A later version of [`Seen`], which also handles [`OtherEvent`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SeenV2(Vec<String>);

impl Projection for SeenV2 {
    type AggregateId = Uuid;
    type InstanceId = ();
    type Metadata = TestMetadata;

    const KIND: &'static str = Seen::KIND;

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> Filters<S, Self>
    where
        S: event::Store<Id = Uuid, Metadata = TestMetadata>,
    {
        Filters::new().event::<TestEvent>().event::<OtherEvent>()
    }
}

impl ApplyProjection<TestEvent> for SeenV2 {
    fn apply_projection(&mut self, _: EventContext<'_, Uuid, TestMetadata>, event: &TestEvent) {
        self.0.push(event.data.clone());
    }
}

impl ApplyProjection<OtherEvent> for SeenV2 {
    fn apply_projection(&mut self, _: EventContext<'_, Uuid, TestMetadata>, _: &OtherEvent) {
        self.0.push("other".to_string());
    }
}

/// Load `P` with [`Repository::load_projection_with_snapshot`], or with a
/// subscription.
async fn load_with_snapshots<P>(
    repo: &Repository<Store<Uuid, TestMetadata>>,
    pool: &PgPool,
    subscribe: bool,
) -> P
where
    P: Projection<AggregateId = Uuid, InstanceId = (), Metadata = TestMetadata>
        + Clone
        + Serialize
        + serde::de::DeserializeOwned
        + Send
        + Sync
        + 'static,
{
    let snapshots = snapshot::Store::new(pool.clone());
    if !subscribe {
        return repo
            .load_projection_with_snapshot(&(), &snapshots, Policy::Always)
            .await
            .unwrap();
    }
    let subscription = repo
        .subscribe::<P>(())
        .with_snapshots(snapshots, Policy::Always)
        .start()
        .await
        .unwrap();
    let projection = subscription.current();
    subscription.stop().await.unwrap();
    projection
}

/// The last event is one that both versions receive, so both save a snapshot at
/// the same checkpoint. Neither must replace the other or keep it from saving.
#[tokio::test]
async fn changing_a_projections_events_rebuilds_it() {
    for subscribe in [false, true] {
        let db = TestDb::new().await;
        let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
        store.migrate().await.unwrap();
        snapshot::migrate(&db.pool).await.unwrap();
        store
            .commit_events(
                "test.agg",
                &Uuid::new_v4(),
                NonEmpty::new(OtherEvent),
                &metadata(),
            )
            .await
            .unwrap();
        raw_insert(&db.pool, Uuid::new_v4(), "test").await;
        let repo = Repository::new(store);

        let old: Seen = load_with_snapshots(&repo, &db.pool, subscribe).await;
        assert_eq!(old.0, ["test"]);
        let new: SeenV2 = load_with_snapshots(&repo, &db.pool, subscribe).await;
        assert_eq!(new.0, ["other", "test"]);

        // With no events to replay, the state can only come from a snapshot.
        sqlx::query("DELETE FROM es_events")
            .execute(&db.pool)
            .await
            .unwrap();
        let old: Seen = load_with_snapshots(&repo, &db.pool, subscribe).await;
        assert_eq!(old.0, ["test"]);
        let new: SeenV2 = load_with_snapshots(&repo, &db.pool, subscribe).await;
        assert_eq!(new.0, ["other", "test"]);
    }
}
