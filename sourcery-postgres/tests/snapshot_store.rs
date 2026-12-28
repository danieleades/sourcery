//! Integration tests for the `PostgreSQL` snapshot store.
//!
//! These tests require Docker to be running and will spin up a `PostgreSQL`
//! container using testcontainers.

use sourcery_core::snapshot::{Snapshot, SnapshotStore};
use sourcery_postgres::snapshot::Store;
use sqlx::PgPool;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;
use uuid::Uuid;

/// Test helper to set up a `PostgreSQL` container and connection pool.
struct TestDb {
    _container: ContainerAsync<Postgres>,
    pool: PgPool,
}

impl TestDb {
    async fn new() -> Self {
        let container = Postgres::default().start().await.unwrap();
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

#[tokio::test]
async fn migrate_creates_snapshot_table() {
    let db = TestDb::new().await;
    let store = Store::new(db.pool.clone());

    store.migrate().await.unwrap();

    // Verify the table exists by querying it
    let result: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM es_snapshots")
        .fetch_one(&db.pool)
        .await
        .unwrap();

    assert_eq!(result.0, 0);
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let db = TestDb::new().await;
    let store = Store::new(db.pool.clone());

    // Running migrate multiple times should not error
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
}

#[tokio::test]
async fn load_returns_none_for_nonexistent_snapshot() {
    let db = TestDb::new().await;
    let store = Store::new(db.pool.clone());
    store.migrate().await.unwrap();

    let id = Uuid::new_v4();
    let result = store.load::<String>("test.aggregate", &id).await.unwrap();

    assert!(result.is_none());
}

/// Save `data` at `position`.
async fn save<Id>(store: &Store, kind: &str, id: &Id, position: i64, data: &str)
where
    Id: serde::Serialize + Send + Sync,
{
    store
        .save(kind, id, Snapshot { position, data })
        .await
        .unwrap();
}

/// Load the stored position and data.
async fn load<Id>(store: &Store, kind: &str, id: &Id) -> (i64, String)
where
    Id: serde::Serialize + Send + Sync,
{
    let snapshot = store.load(kind, id).await.unwrap().unwrap();
    (snapshot.position, snapshot.data)
}

#[tokio::test]
async fn save_keeps_the_latest_position() {
    let db = TestDb::new().await;
    let store = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let id = Uuid::new_v4();

    for (position, data, expected) in [
        (10, "first", (10, "first")),
        (5, "older", (10, "first")),
        (10, "same", (10, "first")),
        (20, "newer", (20, "newer")),
    ] {
        save(&store, "test.aggregate", &id, position, data).await;
        let (position, data) = load(&store, "test.aggregate", &id).await;
        assert_eq!((position, data.as_str()), expected);
    }
}

#[tokio::test]
async fn kinds_and_ids_are_isolated() {
    let db = TestDb::new().await;
    let store = Store::new(db.pool.clone());
    store.migrate().await.unwrap();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    // Any serialisable id works, not just `Uuid`.
    let sku = "WIDGET-001".to_string();

    save(&store, "kind.a", &a, 1, "a").await;
    save(&store, "kind.b", &a, 2, "other kind").await;
    save(&store, "kind.a", &b, 3, "other id").await;
    save(&store, "kind.a", &sku, 4, "string id").await;

    assert_eq!(load(&store, "kind.a", &a).await, (1, "a".into()));
    assert_eq!(load(&store, "kind.b", &a).await, (2, "other kind".into()));
    assert_eq!(load(&store, "kind.a", &b).await, (3, "other id".into()));
    assert_eq!(load(&store, "kind.a", &sku).await, (4, "string id".into()));
}
