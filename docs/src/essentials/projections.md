# Projections

A projection is a read model that is built from events. It can combine events from any number of aggregates. This one has the balance of every account:

```rust,ignore
{{#include ../../../examples/guide/src/projections.rs:balances}}
```

Load it from the repository:

```rust,ignore
{{#include ../../../examples/guide/src/projections.rs:load}}
```

This reads all of the relevant events and applies them, so the result is always up to date. When there are too many events to read each time, there are three alternatives:

- [Subscriptions](subscriptions.md) keep the projection in memory, and update it as events are stored.
- [Snapshots](../advanced/snapshots.md) save the projection, so that only newer events need to be read.
- [SQL read models](../advanced/sql-read-models.md) store the data in database tables. They're the best choice for searching and pagination.

## Event Context

The `ctx` argument has information about the event:

| Field | Description |
|-------|-------------|
| `aggregate_id` | The ID of the event's aggregate |
| `aggregate_kind` | The `kind` of the event's aggregate |
| `event_id` | The unique ID of the event |
| `event_kind` | The `kind` of the event |
| `metadata` | The event's [metadata](metadata.md) |

## One Instance per Aggregate

Add `aggregate = Type` to build a separate instance for each aggregate, from only that aggregate's events:

```rust,ignore
{{#include ../../../examples/guide/src/projections.rs:summary}}
```

Pass the aggregate's ID to load it:

```rust,ignore
{{#include ../../../examples/guide/src/projections.rs:load_summary}}
```

This projection has no `events(...)` list, so it receives all of the account's events as an `AccountEvent`. You can also list specific events, and implement `ApplyProjection` for each one.

## Attributes

| Attribute | Required | Description |
|-----------|----------|-------------|
| `kind = "name"` | Yes | The name that snapshots are stored under. It must be unique to this projection |
| `events(E1, E2)` | Unless `aggregate` is set | The events to include |
| `aggregate = Type` | No | Build one instance for each aggregate of this type |
| `metadata = Type` | No | The store's metadata type. The default is `()` |
| `aggregate_id = Type` | No | The store's ID type. The default is `String` |

To select events in other ways, see [Custom Filters](../advanced/custom-filters.md).
