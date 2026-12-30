# Custom Stores

Sourcery includes an in-memory store for testing and a [PostgreSQL store](../core-traits/stores.md#built-in-postgresql) for production. This guide walks through implementing `event::Store` for another database. The examples use SQL, and leave out what a store needs for [subscriptions](subscriptions.md#the-subscriptionstore-trait).

## The `event::Store` Trait

See [Stores](../core-traits/stores.md) for the full trait definition.

## Design Decisions

### Position Type

Positions must increase within a stream, because every write uses them to check that nobody else has written since the stream was read. Don't use `()`: all positions would be equal, so conflicting writes would go unnoticed.

| Position Type | Use Case |
|---------------|----------|
| `u64` / `i64` | Global sequence number |
| `(i64, i32)` | Timestamp + sequence for distributed systems |

### Storage Schema

A typical SQL schema:

```sql
CREATE TABLE events (
    position BIGSERIAL PRIMARY KEY,
    event_id UUID NOT NULL DEFAULT gen_random_uuid(),
    aggregate_kind TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    event_kind TEXT NOT NULL,
    data JSONB NOT NULL,
    metadata JSONB NOT NULL,
    created_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE INDEX idx_events_aggregate
    ON events (aggregate_kind, aggregate_id, position);

CREATE INDEX idx_events_kind
    ON events (event_kind, position);
```

## Implementation Skeleton

```rust,ignore
use std::future::Future;
use futures_core::Stream;
use sourcery::{DomainEvent, event::{self, NonEmpty}};

pub struct PostgresEventStore {
    pool: sqlx::PgPool,
}

impl event::Store for PostgresEventStore {
    type Id = String;
    type Position = i64;
    // `()` until the store supports subscriptions
    type Checkpoint = ();
    type Error = sqlx::Error;
    type Metadata = serde_json::Value;
    type Data = serde_json::Value;

    fn decode_event<E>(
        &self,
        stored: &event::Envelope<Self::Id, Self::Position, Self::Data, Self::Metadata>,
    ) -> Result<E, Self::Error>
    where
        E: DomainEvent + serde::de::DeserializeOwned
    {
        serde_json::from_value(stored.data.clone())
            .map_err(|error| sqlx::Error::Decode(error.into()))
    }

    fn stream_version<'a>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
    ) -> impl Future<Output = Result<Option<Self::Position>, Self::Error>> + Send + 'a
    {
        async move {
            todo!("SELECT MAX(position) WHERE aggregate_kind = $1 AND aggregate_id = $2")
        }
    }

    fn commit_events<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> impl Future<Output = Result<event::Committed<Self::Position, Self::Checkpoint>, event::CommitError<Self::Error>>> + Send + 'a
    where
        E: event::Kind + serde::Serialize + Send + Sync + 'a,
        Self::Metadata: Clone,
    {
        async move {
            // Serialize each event with e.kind() and serde_json::to_value(e)
            // INSERT atomically, return event::Committed { last_position, checkpoint }
            todo!()
        }
    }

    fn commit_events_optimistic<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        expected_version: Option<Self::Position>,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> impl Future<Output = Result<event::Committed<Self::Position, Self::Checkpoint>, event::OptimisticCommitError<Self::Position, Self::Error>>> + Send + 'a
    where
        E: event::Kind + serde::Serialize + Send + Sync + 'a,
        Self::Metadata: Clone,
    {
        async move {
            // Check version, return Conflict on mismatch
            // Serialize and INSERT atomically
            todo!()
        }
    }

    fn load_events(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
    ) -> impl Stream<Item = Result<event::Envelope<Self::Id, Self::Position, Self::Data, Self::Metadata>, Self::Error>> + Send
    {
        let mut query = select_events(filters);
        async_stream::try_stream! {
            for await row in query.build().fetch(&self.pool) {
                yield to_envelope(&row?)?;
            }
        }
    }
}
```

## Loading Events

`load_events` returns a stream, and the repository applies each event as it arrives. A store that reads rows as they are needed, like the one above, uses the same small amount of memory however long the history is. The [`async-stream`](https://docs.rs/async-stream) crate lets you write the stream as ordinary `async` code: `yield` each event, and use `?` for errors.

Build a `WHERE` clause from filters with `OR`, ordered by position:

```rust,ignore
fn select_events(filters: &[event::Filter<String, i64>]) -> sqlx::QueryBuilder<sqlx::Postgres> {
    // WHERE (event_kind = 'x' AND position > N)
    //    OR (aggregate_kind = 'a' AND aggregate_id = 'b')
    // ORDER BY position ASC
    todo!()
}
```

An event that matches several filters must be yielded only once.

Each field of a filter that is `None` doesn't restrict anything. In particular, `event_kind` is `None` when loading an aggregate, which needs every event in its stream.

If your database client can only return a list, yield its items. Memory then grows with the history, but everything works:

```rust,ignore
async_stream::try_stream! {
    for event in self.fetch_all(filters).await? {
        yield event;
    }
}
```

### Reading in Pages

All the events must come from one consistent view of the store. A single SQL statement gives you that. Several queries, one per page, might not: in the schema above, positions are assigned when an event is inserted but become visible when its transaction commits. An event can therefore appear *behind* the page you have just read, and the load would skip it while including later ones.

To read in pages safely, do one of these:

- Run every query in one `REPEATABLE READ` transaction, or use a server-side cursor.
- Make sure that positions become visible in order, for example by letting only one writer commit at a time.

### Holding a Connection

A streaming store keeps its connection until the stream ends or is dropped. The repository never needs a second connection while it is reading a stream. If you read a stream yourself, avoid using the same pool inside the loop, because tasks that each hold one connection and wait for another can deadlock.

## Optimistic Concurrency

The repository relies on `commit_events_optimistic` to reject conflicting writes, so the check and the insert must be atomic. One way is a unique version per stream:

```sql
ALTER TABLE events ADD COLUMN stream_version INT NOT NULL;

CREATE UNIQUE INDEX idx_events_stream_version
    ON events (aggregate_kind, aggregate_id, stream_version);
```

```rust,ignore
// In commit_events_optimistic:
// 1. Get the stream's latest position and stream_version
// 2. Compare the position against expected_version, which is a position too
// 3. If mismatch, return event::OptimisticCommitError::Conflict(event::ConcurrencyConflict { expected, actual })
// 4. Insert with stream_version + 1
// 5. Handle unique constraint violation as concurrency conflict
```

## Event Stores for Different Databases

### DynamoDB

```text
Table: events
  PK: {aggregate_kind}#{aggregate_id}
  SK: {position:012d}  (zero-padded for sorting)
  GSI: event_kind-position-index
```

### MongoDB

```javascript
{
  _id: ObjectId,
  aggregateKind: "account",
  aggregateId: "ACC-001",
  eventKind: "account.deposited",
  position: NumberLong(1234),
  data: { ... },
  metadata: { ... }
}
```

### S3 (Append-Only Log)

```text
s3://bucket/events/{aggregate_kind}/{aggregate_id}/{position}.json
s3://bucket/events-by-kind/{event_kind}/{position}.json  (symlinks/copies)
```

## Testing Your Store

Use the same test patterns as `inmemory::Store`:

```rust,ignore
use sourcery::{DomainEvent, event::{self, NonEmpty, Store as _}};
use tokio_stream::StreamExt as _;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, DomainEvent)]
#[event(kind = "my-event")]
struct MyEvent { data: String }

#[tokio::test]
async fn test_commit_and_load() {
    let store = PostgresEventStore { pool: test_pool().await };
    let id = "ACC-001".to_string();
    let metadata = serde_json::json!({});

    // Commit events
    let events = NonEmpty::singleton(MyEvent { data: "test".into() });
    store.commit_events("account", &id, events, &metadata).await.unwrap();

    // Load and verify
    let loaded = store
        .load_events(&[
            event::Filter::for_aggregate("my-event", "account", id)
        ])
        .collect::<Result<Vec<_>, _>>()
        .await
        .unwrap();

    assert_eq!(loaded.len(), 1);
}

#[tokio::test]
async fn test_optimistic_concurrency() {
    let store = PostgresEventStore { pool: test_pool().await };
    let id = "ACC-002".to_string();
    let metadata = serde_json::json!({});

    // Create initial event
    let events = NonEmpty::singleton(MyEvent { data: "first".into() });
    store.commit_events_optimistic("account", &id, None, events, &metadata).await.unwrap();

    // Concurrent write with wrong version should fail
    let events = NonEmpty::singleton(MyEvent { data: "second".into() });
    let result = store
        .commit_events_optimistic("account", &id, Some(999), events, &metadata)
        .await;

    assert!(matches!(result, Err(event::OptimisticCommitError::Conflict(_))));
}
```

## Next

[Test Framework](../testing/test-framework.md) — Testing aggregates in isolation
