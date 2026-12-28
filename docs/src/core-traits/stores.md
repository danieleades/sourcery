# Stores

The crate separates storage concerns into two traits:

- `EventStore` for event persistence
- `SnapshotStore` for aggregate/projection snapshots

Stores own serialisation and deserialisation.

## The `EventStore` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/store.rs:event_store_trait}}
```

## Built-in: `inmemory::Store`

For testing and prototyping:

```rust,ignore
use sourcery::store::inmemory;

// Unit metadata
let store: inmemory::Store<String, ()> = inmemory::Store::new();

// Custom metadata
let store: inmemory::Store<String, MyMetadata> = inmemory::Store::new();
```

The in-memory store uses `serde_json` and supports globally ordered positions.

## Committing Events

```rust,ignore
use nonempty::NonEmpty;

let events = NonEmpty::singleton(my_event);

// Append without a version check (the repository never does this)
store.append("account", &account_id, ExpectedVersion::Any, events.clone(), &metadata).await?;

// Append only if the stream is still at the expected version
store
    .append("account", &account_id, ExpectedVersion::Exact(expected_version), events, &metadata)
    .await?;
```

`append` fails with `CommitError::Conflict` when the stream isn't as expected. Use `ExpectedVersion::NoStream` to require a new one.

## Loading Events with Filters

```rust,ignore
// All events of one kind
EventFilter::for_event("account.deposited")

// One aggregate instance
EventFilter::for_aggregate("account.deposited", "account", "ACC-001")

// Incremental loading
EventFilter::for_event("account.deposited").after(100)
```

## `StoredEvent` in Practice

`load_events` returns `StoredEvent<Id, Pos, Data, Metadata>`, containing:

- envelope fields (`aggregate_kind`, `aggregate_id`, `kind`, `position`)
- serialised payload (`data`)
- metadata (`metadata`)

Use `EventStore::decode_event()` to deserialise payloads into domain events.

For the exact field layout, see API docs for `StoredEvent`.

## The `SnapshotStore` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/snapshot.rs:snapshot_store_trait}}
```

See [Snapshots](../advanced/snapshots.md) for policy and usage guidance.

## Implementing a Custom Store

See [Custom Stores](../advanced/custom-stores.md) for a practical guide.

## Next

[The Aggregate Derive](../derive-macros/aggregate-derive.md) — Reducing boilerplate with macros
