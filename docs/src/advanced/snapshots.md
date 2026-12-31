# Snapshots

An aggregate is normally rebuilt from all of its events each time it's loaded. A snapshot stores its state at a point in time, so that only the events after that point need to be read.

Snapshots are an optimisation. Most aggregates don't need them until they have several hundred events.

## Aggregates

Add a snapshot store and a policy to the repository:

```rust,ignore
{{#include ../../../examples/guide/src/snapshots.rs:aggregates}}
```

The aggregate must implement `Serialize` and `Deserialize`. `load` and commands then use snapshots automatically.

The policy controls when a snapshot is stored:

| Policy | Stores a snapshot |
|--------|-------------------|
| `Every(n)` | After at least `n` new events. 100 is a reasonable starting point |
| `Always` | After every command |
| `Never` | Never, but existing snapshots are still used |

In production, use `snapshot::postgres::Store`. See [PostgreSQL](../essentials/postgresql.md#checkpoints-and-snapshots).

## Projections

The projection must also implement `Serialize` and `Deserialize`:

```rust,ignore
{{#include ../../../examples/guide/src/snapshots.rs:projection}}
```

Pass the snapshot store when you load the projection:

```rust,ignore
{{#include ../../../examples/guide/src/snapshots.rs:load}}
```

You can also use snapshots with a [subscription](../essentials/subscriptions.md), so that it doesn't need to read all events when it starts:

```rust,ignore
{{#include ../../../examples/guide/src/snapshots.rs:subscribe}}
```

A subscription also stores a snapshot when you call `stop()`, unless the policy is `Never`.

With PostgreSQL, create separate `snapshot::postgres::Store` values for aggregates and projections. They use different tables, and the compiler infers which one each store is for.

## Invalidate Old Snapshots

A snapshot may be wrong after you change the code that built it:

| Change | Required action |
|--------|-----------------|
| The events that a projection includes | None. The projection is rebuilt automatically |
| A projection's fields, or how it handles an event | Change the projection's `kind`, so that it's rebuilt |
| An aggregate's fields, or how it handles an event | Delete the aggregate's snapshots |

If you only rename a field, you can use `#[serde(alias = "old_name")]` instead.

Don't change the `kind` of an *aggregate*, because its events are stored under that name.

Old projection snapshots aren't deleted automatically. This means that they're still available if you roll back a release. To delete them later:

```sql
DELETE FROM es_checkpoints
WHERE kind = 'total-deposits'
  AND created_at < now() - interval '30 days';
```

This table also contains [reactor checkpoints](../essentials/postgresql.md#tables), so always specify the `kind`.
