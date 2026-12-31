# Custom Stores

To use a database that Sourcery doesn't support, implement `event::Store` for it. This is enough for commands and projections. [Subscriptions and reactors](#subscriptions) and [snapshots](#snapshots) each need an additional trait.

## Outline

```rust,ignore
{{#include ../../../examples/guide/src/custom_stores.rs:store}}
```

This is a possible table for a SQL database:

```sql
CREATE TABLE events (
    position BIGSERIAL PRIMARY KEY,
    event_id UUID NOT NULL DEFAULT gen_random_uuid(),
    aggregate_kind TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    stream_version INT NOT NULL,
    event_kind TEXT NOT NULL,
    data JSONB NOT NULL,
    metadata JSONB NOT NULL,
    UNIQUE (aggregate_kind, aggregate_id, stream_version)
);

CREATE INDEX ON events (aggregate_kind, aggregate_id, position);
CREATE INDEX ON events (event_kind, position);
```

## Store Events

- The events passed to one call must be stored atomically.
- Positions must increase within each aggregate. If you use `()` as the position type, conflicts can't be detected.
- `commit_events_optimistic` must compare the version and store the events in one atomic operation. If two writers can both pass the check before either of them stores its events, conflicts are missed.

The unique constraint in the table above provides this. Read the aggregate's latest `position` and `stream_version`, compare the position with `expected_version`, and insert the events with the next `stream_version`. If the position is different, or the insert violates the constraint, return `OptimisticCommitError::Conflict`.

## Load Events

`load_events` must return the events that match *any* of the filters, in order of position and without duplicates. A filter field that is `None` matches everything.

It returns a stream, so that a long history doesn't need to fit in memory. If your database client returns a list, yield its items individually.

All events must come from a consistent view of the database. A single SQL query provides this. If you load events in pages, use a cursor or a single `REPEATABLE READ` transaction. Otherwise, an event that commits between two pages could be missed.

When you consume a stream from `load_events`, don't request another connection from the same pool inside the loop. If several tasks do this at once, they can deadlock.

## Subscriptions

To support subscriptions and reactors, implement `subscription::Store`:

```rust,ignore
{{#include ../../../sourcery-core/src/subscription.rs:subscription_store_trait}}
```

- **Events must be delivered in order, without gaps.** Checkpoints must increase, and an event must not appear at or before a checkpoint that has already been delivered. [How It Works](how-it-works.md#event-ordering-in-postgresql) describes how this can go wrong.
- **Send `Delivery::Frontier`** after passing events that don't match the filters. Otherwise, waiting for a consistency token may never finish.
- **`latest_checkpoint` must include all stored events**, regardless of any filters.
- **When loading events for a snapshot, stop at the `frontier`.** No more events can appear before it, so the snapshot is complete up to that point.

## Snapshots

To support snapshots, implement `snapshot::Store`:

```rust,ignore
{{#include ../../../sourcery-core/src/snapshot.rs:snapshot_store_trait}}
```

Concurrent writers can finish in any order, so `save` must not replace a snapshot that has the same position or a later one.

Projection snapshots use `projection::SnapshotId` as their ID. Implement the trait for this type as well, or for all IDs that can be serialised.

## Tests

We recommend testing at least these cases:

- Events are returned in order, with the data that was stored.
- An event that matches two filters is only returned once.
- No events are stored if `expected_version` is wrong.
- If two writers use the same `expected_version` at the same time, only one of them succeeds.
- A subscription receives an event whose transaction commits late.
