# Stores

Each kind of storage has its own trait, in the module it belongs to:

- `event::Store` for event persistence
- `subscription::Store` for event stores that can also push new events to subscribers
- `snapshot::Store` for aggregate/projection snapshots

Stores own serialisation and deserialisation.

## The `event::Store` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/event.rs:event_store_trait}}
```

## Built-in: `inmemory::Store`

For testing and prototyping:

```rust,ignore
use sourcery::event::inmemory;

// Unit metadata
let store: inmemory::Store<String, ()> = inmemory::Store::new();

// Custom metadata
let store: inmemory::Store<String, MyMetadata> = inmemory::Store::new();
```

The in-memory store uses `serde_json` and supports globally ordered positions.

## Built-in: PostgreSQL

For production, with the `postgres` feature:

```rust,ignore
use sourcery::event::postgres;

let store: postgres::Store<String, MyMetadata> = postgres::Store::new(pool);
store.migrate().await?;
```

`pool` is a `sqlx::PgPool`. `migrate` creates the tables if they don't exist. It needs PostgreSQL 13 or later.

## Committing Events

```rust,ignore
use sourcery::event::NonEmpty;

let events = NonEmpty::singleton(my_event);

// Append without a version check (the repository never does this)
store.commit_events("account", &account_id, events.clone(), &metadata).await?;

// Append only if the stream is still at the expected version
store
    .commit_events_optimistic("account", &account_id, Some(expected_version), events, &metadata)
    .await?;
```

`commit_events_optimistic` fails with `event::ConcurrencyConflict` when the expected and actual stream versions differ.

## Loading Events with Filters

```rust,ignore
// All events of one kind
event::Filter::for_event("account.deposited")

// One aggregate instance
event::Filter::for_aggregate("account.deposited", "account", "ACC-001")

// Incremental loading
event::Filter::for_event("account.deposited").after(100)
```

`load_events` returns a stream, so that a long history doesn't have to fit in memory. Usually the repository reads it for you. To read it yourself:

```rust,ignore
use std::pin::pin;
use tokio_stream::StreamExt;

let filters = [event::Filter::for_event("account.deposited")];

// One at a time
let mut events = pin!(store.load_events(&filters));
while let Some(event) = events.next().await {
    let deposit: FundsDeposited = store.decode_event(&event?)?;
}

// All at once
let events: Vec<_> = store.load_events(&filters).collect::<Result<_, _>>().await?;
```

## `event::Envelope` in Practice

`load_events` yields `event::Envelope<Id, Pos, Data, Metadata>`, containing:

- envelope fields (`aggregate_kind`, `aggregate_id`, `kind`, `position`)
- serialised payload (`data`)
- metadata (`metadata`)

Use `event::Store::decode_event()` to deserialise a payload into any type that implements `DeserializeOwned`. It does not check the event's `kind`; `event::Decode` does that when loading aggregates and projections.

For the exact field layout, see API docs for `event::Envelope`.

## The `snapshot::Store` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/snapshot.rs:snapshot_store_trait}}
```

See [Snapshots](../advanced/snapshots.md) for policy and usage guidance.

## Implementing a Custom Store

See [Custom Stores](../advanced/custom-stores.md) for a practical guide.

## Next

[The Aggregate Derive](../derive-macros/aggregate-derive.md) — Reducing boilerplate with macros
