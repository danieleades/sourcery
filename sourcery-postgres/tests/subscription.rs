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
use sourcery_postgres::{Store, snapshot, subscription::Watermark};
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

/// Insert one event directly, returning `(position, xid)`. Used to construct
/// precise concurrency scenarios that `commit_events` (which commits
/// immediately) cannot express.
async fn raw_insert<'c>(
    executor: impl sqlx::PgExecutor<'c>,
    aggregate_id: Uuid,
    data: &str,
) -> (i64, i64) {
    sqlx::query_as(
        "INSERT INTO es_events (aggregate_kind, aggregate_id, event_kind, data, metadata) VALUES \
         ($1, $2, $3, $4, $5) RETURNING position, xid",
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

/// The core regression test for the sequence-gap problem.
///
/// Transaction A reserves a low `(xid, position)` and stays open while
/// transaction B commits a higher one. A naive position cursor would deliver B
/// and then skip A forever. The high-water-mark must withhold *both* until A
/// settles, then deliver them in `(xid, position)` order.
#[tokio::test]
async fn in_flight_transaction_gap_is_not_skipped() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();

    // A acquires its xid and a low position first, then stays open.
    let mut tx_a = db.pool.begin().await.unwrap();
    let (pos_a, xid_a) = raw_insert(&mut *tx_a, id, "A").await;

    // B starts later (higher xid), writes a higher position, and commits.
    let mut tx_b = db.pool.begin().await.unwrap();
    let (pos_b, xid_b) = raw_insert(&mut *tx_b, id, "B").await;
    tx_b.commit().await.unwrap();

    assert!(xid_a < xid_b, "A must have the older transaction id");
    assert!(pos_a < pos_b, "A must have the lower position");

    let filters = event_filters();
    let mut stream = pin!(store.subscribe(&filters, None));

    // While A is in-flight, B is withheld (its xid is at/above xmin) even
    // though it is committed — no event is delivered. Frontiers may still
    // arrive, but only below A's xid (xmin is pinned by A), so they never cover
    // B.
    assert!(
        no_event_within(&mut stream, Duration::from_millis(900)).await,
        "B must not be delivered while A is in-flight"
    );

    // Once A settles, both become deliverable, in (xid, position) order.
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
async fn checkpoint_store_round_trip_and_staleness() {
    let db = TestDb::new().await;
    let store = snapshot::Store::new(db.pool.clone());
    snapshot::migrate(&db.pool).await.unwrap();

    let instance = "dashboard".to_string();

    // Store a checkpoint at (xid 5, position 10) with projection state 42.
    store
        .save(
            "report",
            &instance,
            Snapshot {
                position: Watermark {
                    xid: 5,
                    position: 10,
                },
                data: 42,
            },
        )
        .await
        .unwrap();

    let loaded: Option<Snapshot<Watermark, i32>> = store.load("report", &instance).await.unwrap();
    let loaded = loaded.unwrap();
    assert_eq!(
        loaded.position,
        Watermark {
            xid: 5,
            position: 10
        }
    );
    assert_eq!(loaded.data, 42);

    // A stale (lower) checkpoint must be ignored, leaving the stored one
    // intact.
    store
        .save(
            "report",
            &instance,
            Snapshot {
                position: Watermark {
                    xid: 5,
                    position: 9,
                },
                data: 7,
            },
        )
        .await
        .unwrap();

    let after: Option<Snapshot<Watermark, i32>> = store.load("report", &instance).await.unwrap();
    assert_eq!(after.unwrap().data, 42, "stale save must not overwrite");
}

/// Writers racing to create a stream must not draw a transaction id before they
/// hold its lock, or a subscription would deliver the stream out of order.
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

    let (position, _) = raw_insert(&db.pool, Uuid::new_v4(), "after the outage").await;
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
    let mut slow = db.pool.begin().await.unwrap();
    raw_insert(&mut *slow, Uuid::new_v4(), "slow").await;
    raw_insert(&db.pool, Uuid::new_v4(), "fast").await;

    // Only settled events count towards a snapshot, and there is one so far.
    for policy in [Policy::Never, Policy::Every(2)] {
        let seen: Seen = repo
            .load_projection_with_snapshot(&(), &snapshots, policy)
            .await
            .unwrap();
        assert_eq!(seen.0, ["settled", "fast"]);
        let snapshot: Option<Snapshot<Watermark, Seen>> =
            snapshots.load(Seen::KIND, &()).await.unwrap();
        assert!(snapshot.is_none());
    }

    // The committed write is visible even though it is not settled yet...
    let seen: Seen = repo
        .load_projection_with_snapshot(&(), &snapshots, Policy::Always)
        .await
        .unwrap();
    assert_eq!(seen.0, ["settled", "fast"]);

    // ...but the snapshot stops short of it.
    let id = SnapshotId::new::<Seen, Store<Uuid, TestMetadata>>(&());
    let snapshot: Snapshot<Watermark, Seen> =
        snapshots.load(Seen::KIND, &id).await.unwrap().unwrap();
    assert_eq!(snapshot.data.0, ["settled"]);

    slow.commit().await.unwrap();
    let seen: Seen = repo
        .load_projection_with_snapshot(&(), &snapshots, Policy::Always)
        .await
        .unwrap();
    assert_eq!(seen.0, ["settled", "slow", "fast"]);
}

#[tokio::test]
async fn the_frontier_stops_short_of_a_running_transaction() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    raw_insert(&db.pool, Uuid::new_v4(), "final").await;
    let mut slow = db.pool.begin().await.unwrap();
    raw_insert(&mut *slow, Uuid::new_v4(), "slow").await;
    raw_insert(&db.pool, Uuid::new_v4(), "fast").await;

    let load = async |after: Option<&Watermark>, up_to: Option<&Watermark>| -> Vec<String> {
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
    let frontier = store.frontier().await.unwrap();
    slow.commit().await.unwrap();

    // Committed after the frontier was read, so it must come after it.
    assert_eq!(load(None, frontier.as_ref()).await, ["final"]);
    assert_eq!(load(frontier.as_ref(), None).await, ["slow", "fast"]);

    let frontier = store.frontier().await.unwrap();
    let all = ["final", "slow", "fast"];
    assert_eq!(load(None, frontier.as_ref()).await, all);
    assert_eq!(load(frontier.as_ref(), None).await, [""; 0]);
}

#[tokio::test]
async fn load_range_honours_filter_position() {
    let db = TestDb::new().await;
    let store: Store<Uuid, TestMetadata> = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let (first, _) = raw_insert(&db.pool, Uuid::new_v4(), "first").await;
    let (second, _) = raw_insert(&db.pool, Uuid::new_v4(), "second").await;

    let filters = event_filters().map(|filter| filter.after(first));
    let positions: Vec<i64> = store
        .load_range(&filters, None, None)
        .map(|loaded| loaded.unwrap().position)
        .collect()
        .await;
    assert_eq!(positions, [second]);
}

struct Ignore;

impl Reactor for Ignore {
    type AggregateId = Uuid;
    type Metadata = TestMetadata;

    const KIND: &'static str = Seen::KIND;

    fn filters<S>(&self) -> reactor::Filters<S, Self>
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
    let (position, xid) = raw_insert(&db.pool, Uuid::new_v4(), "event").await;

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
    assert_eq!(saved.position, Watermark { xid, position });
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
