# Projections

Projections are read models built by replaying events. They are designed for queries. `load_projection` includes every event saved so far, while a [subscription](../advanced/subscriptions.md) may be slightly behind.

## Recommended Default Path

For most projections, keep to this shape:

1. `#[derive(Projection)]`
2. `#[projection(kind = "...", events(...))]`
3. `impl ApplyProjection<E>` for each event

```rust,ignore
use sourcery::{ApplyProjection, EventContext};

#[derive(Debug, Default, sourcery::Projection)]
#[projection(kind = "account-summary", events(FundsDeposited, FundsWithdrawn))]
pub struct AccountSummary {
    pub accounts: HashMap<String, i64>,
}

impl ApplyProjection<FundsDeposited> for AccountSummary {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &FundsDeposited,
    ) {
        *self.accounts.entry(ctx.aggregate_id.clone()).or_default() += event.amount;
    }
}

impl ApplyProjection<FundsWithdrawn> for AccountSummary {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &FundsWithdrawn,
    ) {
        *self.accounts.entry(ctx.aggregate_id.clone()).or_default() -= event.amount;
    }
}
```

Listing `events(...)` auto-generates `Projection::filters()` for the common case.

## Loading Projections

```rust,ignore
// Singleton projection (InstanceId = ())
let summary = repository
    .load_projection::<AccountSummary>(&())
    .await?;

// Instance projection (InstanceId = String)
let report = repository
    .load_projection::<CustomerReport>(&customer_id)
    .await?;
```

## When to Implement `Projection` Manually

Use manual filters when you need:

- Dynamic filtering
- Instances that aren't [one per aggregate](../derive-macros/projection-derive.md#one-instance-per-aggregate)
- Non-default initialisation
- Full control over `Id`, `InstanceId`, or `Metadata`

### Example: Scoped Instance Filter

```rust,ignore
impl Projection for AccountComparison {
    const KIND: &'static str = "account-comparison";
    type AggregateId = String;
    type InstanceId = (String, String);
    type Metadata = ();

    fn init(ids: &Self::InstanceId) -> Self {
        Self {
            left_id: ids.0.clone(),
            right_id: ids.1.clone(),
            ..Self::default()
        }
    }

    fn filters<S>(ids: &Self::InstanceId) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        let (left, right) = ids;
        projection::Filters::new()
            .events_for::<Account>(left)
            .events_for::<Account>(right)
    }
}
```

## `projection::Filters` Cheat Sheet

```rust,ignore
projection::Filters::new()
    .event::<FundsDeposited>()                 // Global: all aggregates
    .event_for::<Account, FundsWithdrawn>(&id) // One event type, one aggregate instance
    .events::<AccountEvent>()                  // All kinds in an event enum
    .events_for::<Account>(&id)                // All event kinds for one aggregate instance
```

| Method | Scope |
|--------|-------|
| `.event::<E>()` | All events of type `E` across all aggregates |
| `.event_for::<A, E>(&id)` | Events of type `E` from one aggregate instance |
| `.events::<Enum>()` | All event kinds of a type that implements `event::Decode` |
| `.events_for::<A>(&id)` | All event kinds for one aggregate instance. Fails on [events that the aggregate doesn't list](../advanced/event-versioning.md#removing-an-event) |

Filters can overlap. Each `ApplyProjection<E>` implementation receives a matching event once, however many filters for `E` match it. If you register both an event type and an enum containing it, both implementations run, so make sure they don't count the same thing twice.

## Metadata in Projections

Use `metadata = ...` in the derive attribute for the common case:

```rust,ignore
#[derive(Debug, Default, sourcery::Projection)]
#[projection(kind = "audit-log", metadata = EventMetadata, events(FundsDeposited))]
struct AuditLog {
    entries: Vec<AuditEntry>,
}

impl ApplyProjection<FundsDeposited> for AuditLog {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &FundsDeposited,
    ) {
        self.entries.push(AuditEntry {
            timestamp: ctx.metadata.timestamp,
            user: ctx.metadata.user_id.clone(),
            action: format!("Deposited {} to {}", event.amount, ctx.aggregate_id),
        });
    }
}
```

## Singleton vs Instance Projections

- **Singleton** (`InstanceId = ()`): one global projection.
- **Instance** (`InstanceId = String` or custom type): one projection per instance ID.

`apply_projection` receives the aggregate ID in its `EventContext`, not the instance ID. If handlers need instance context, store it during `init`.

## Trait Reference

For full signatures, see the API docs:

- `Projection`
- `ApplyProjection<E>`

You can also inspect the trait definitions directly:

```rust,ignore
{{#include ../../../sourcery-core/src/projection.rs:projection_trait}}
{{#include ../../../sourcery-core/src/projection.rs:apply_projection_trait}}
```

## Snapshotting Projections

Projections support snapshots for faster loading. See [Snapshots — Projection Snapshots](../advanced/snapshots.md#projection-snapshots).

## Projections vs Aggregates

| Aspect | Aggregate | Projection |
|--------|-----------|------------|
| Purpose | Enforce invariants | Serve queries |
| State source | Own events only | Any events |
| Receives IDs | No (in envelope) | Yes (in `EventContext`) |
| Receives metadata | No | Yes (in `EventContext`) |
| Consistency | Strong | Strong when loaded, eventual in a subscription |
| Changed by | Commands | Events |

## Next

[Stores](stores.md) — Event persistence and serialisation
