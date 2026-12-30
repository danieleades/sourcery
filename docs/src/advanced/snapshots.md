# Snapshots

Replaying events gets expensive as aggregates accumulate history. Snapshots checkpoint aggregate state, allowing you to skip replaying old events.

## How Snapshots Work

```d2
shape: sequence_diagram

App: Application
Snap: "snapshot::Store"
Store: "event::Store"
Agg: Aggregate

App -> Snap: 'load("account", "ACC-001")'
Snap -> App: "Snapshot at position 1000" {style.stroke-dash: 3}
App -> Agg: "Deserialize snapshot"
App -> Store: "load_events(after: 1000)"
Store -> App: "Events 1001-1050" {style.stroke-dash: 3}
App -> Agg: "apply(event) for each"
```

Instead of replaying all 1050 events, load the snapshot and replay only the 50 new ones.

## Enabling Snapshots

Use `with_snapshots()` when creating the repository:

```rust,ignore
use sourcery::{Repository, event, snapshot};

let repository = Repository::new(event::inmemory::Store::new())
    .with_snapshots(snapshot::inmemory::Store::new(), snapshot::Policy::Every(100));
```

The store decides *how* snapshots are saved, and the policy decides *when*.

## Snapshot Policies

| Policy | Saves | Use for |
|--------|-------|---------|
| `Always` | After every command | Expensive replay, testing |
| `Every(n)` | Once `n` events have accumulated since the last snapshot | Most production workloads |
| `Never` | Never; existing snapshots are still loaded | Read-only replicas, debugging |

Policies work the same way for subscriptions, reactor checkpoints and projection snapshots. Each takes its own policy, so they can share one store and still save at different rates.

Subscriptions and reactors also save when you call `stop()`, even if fewer than `n` events have accumulated. So after a clean shutdown, they carry on from where they stopped. `Never` still never saves.

## The `snapshot::Store` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/snapshot.rs:snapshot_store_trait}}
```

Stores only load and save; the repository applies the policy. Writers can finish out of order, so `save` must never replace a snapshot with one from the same or an earlier position.

## The `Snapshot` Type

```rust,ignore
pub struct Snapshot<Pos, Data> {
    pub position: Pos,
    pub data: Data,
}
```

The `position` indicates which event this snapshot was taken after. When loading, only events after this position need to be replayed.

## Projection Snapshots

Projection snapshots use the same store. Each instance of a projection has its own.
Pass a snapshot store to `load_projection_with_snapshot`:

```rust,ignore
#[derive(Default, Serialize, Deserialize, sourcery::Projection)]
#[projection(kind = "loyalty.summary", events(PointsEarned))]
struct LoyaltySummary {
    total_earned: u64,
}

impl ApplyProjection<PointsEarned> for LoyaltySummary {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &PointsEarned,
    ) {
        self.total_earned += event.points;
    }
}

let snapshots = snapshot::inmemory::Store::new();

let summary: LoyaltySummary = repo
    .load_projection_with_snapshot::<LoyaltySummary, _>(&(), &snapshots, snapshot::Policy::Every(100))
    .await?;
```

Singleton projections use `InstanceId = ()` and pass `&()`. Instance projections
pass their instance identifier.

Projection snapshots require `S: subscription::Store` and `P: Serialize + DeserializeOwned`.
They record the store's `Checkpoint` rather than an event position, so an event whose
transaction commits late is never skipped.

For PostgreSQL, use `snapshot::postgres::Store` for both aggregates and projections. The
compiler infers which position it records from where you use it, so create one for each:

```rust,ignore
snapshot::postgres::migrate(&pool).await?;

let snapshots = snapshot::postgres::Store::new(pool.clone());
let checkpoints = snapshot::postgres::Store::new(pool);

let repo = Repository::new(store).with_snapshots(snapshots, snapshot::Policy::Every(100));
let subscription = repo
    .subscribe::<Dashboard>(())
    .with_snapshots(checkpoints, snapshot::Policy::Every(100))
    .start()
    .await?;
```

A custom store that only handles certain id types must implement `snapshot::Store` for `projection::SnapshotId<'_, InstanceId>` to be used with projections. The built-in stores accept any id that can be serialised.

### Changing a Projection

A snapshot only includes the events that the projection received when it was saved. If you then list another event, the snapshot is missing the older ones of that kind. So a projection's snapshots are saved under its `KIND` and a `SnapshotId`:

```rust,ignore
{{#include ../../../sourcery-core/src/projection.rs:snapshot_id}}
```

A projection with different filters has another `revision`, so it doesn't find the old snapshot:

| Change | What happens |
|--------|--------------|
| Add or remove an event, or change which aggregates it comes from | The projection is rebuilt from the first event |
| Reorder or repeat the same filters | The snapshot is still used |
| Change how an event is applied, or what `init` returns | **Not detected.** Change the projection's `KIND` to rebuild it |

This applies to `load_projection_with_snapshot` and to [subscriptions](subscriptions.md#subscription-snapshots). During a rolling deployment, the old and new versions each use their own snapshot, and you can roll back without rebuilding.

Snapshots of versions you no longer run stay in the store until you delete them. In PostgreSQL, this deletes every snapshot of one projection that hasn't been saved to for 30 days:

```sql
DELETE FROM es_checkpoints
WHERE kind = 'loyalty.summary'
  AND created_at < now() - interval '30 days';
```

Deleting one that is still in use only means that it's rebuilt. The table also holds reactor checkpoints, which must not be deleted, so keep the condition on `kind`.

To read a saved snapshot yourself, such as in a test, use the same id:

```rust,ignore
let id = projection::SnapshotId::new::<LoyaltySummary, event::inmemory::Store<String, ()>>(&());
let saved = snapshots.load::<LoyaltySummary>(LoyaltySummary::KIND, &id).await?;
```

[Reactors](subscriptions.md#changing-a-reactors-events) keep their checkpoint when their events change. Aggregates aren't affected, because loading one fails if it has [an event that the aggregate doesn't list](event-versioning.md#removing-an-event).

## When to Snapshot

| Aggregate Type | Recommendation |
|---------------|----------------|
| Short-lived (< 100 events) | Skip snapshots |
| Medium (100-1000 events) | Every 100-500 events |
| Long-lived (1000+ events) | Every 100 events |
| High-throughput | Every N events, tuned to your SLA |

## Implementing a Custom Store

For PostgreSQL, use `snapshot::postgres::Store`. For another database, implement `snapshot::Store` yourself. See [Custom Stores](custom-stores.md) for a complete guide.

## Snapshot Invalidation

Snapshots are tied to your aggregate's serialised form. When you change the struct:

1. **Add fields** — Use `#[serde(default)]` for backwards compatibility
2. **Remove fields** — Old snapshots still deserialise (extra fields ignored)
3. **Rename fields** — Use `#[serde(alias = "old_name")]`
4. **Change types** — Old snapshots become invalid; delete them

For major changes, delete old snapshots and let them rebuild from events.

## Next

[Event Versioning](event-versioning.md) — Evolving event schemas over time
