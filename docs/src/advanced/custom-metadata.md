# Custom Metadata

Metadata carries infrastructure concerns alongside events without polluting domain types. Common uses include correlation IDs, user context, timestamps, and causation tracking.

## Defining Metadata

Create a struct for your metadata:

```rust,ignore
use serde::{Deserialize, Serialize};
use chrono::{DateTime, Utc};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventMetadata {
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub user_id: String,
    pub timestamp: DateTime<Utc>,
}
```

## Using Metadata with the Store

Configure your store with the metadata type:

```rust,ignore
use sourcery::event::inmemory;

let store: inmemory::Store<String, EventMetadata> = inmemory::Store::new();
```

## Passing Metadata to Commands

Provide metadata when executing commands:

```rust,ignore
let metadata = EventMetadata {
    correlation_id: Uuid::new_v4().to_string(),
    causation_id: None,
    user_id: current_user.id.clone(),
    timestamp: Utc::now(),
};

repository
    .update::<Account>(&account_id, &metadata)
    .execute(&Deposit { amount: 100 })
    .await?;
```

Use `create` when creating a new stream for the first time. Use
`update` for commands on an existing stream, or `upsert` for commands that work on both.

Each event produced by the command receives this metadata.

## Accessing Metadata in Projections

Set metadata in the derive attribute and receive it in `ApplyProjection`:

```rust,ignore
use sourcery::{ApplyProjection, EventContext};

#[derive(Debug, Default, sourcery::Projection)]
#[projection(kind = "audit-log", metadata = EventMetadata, events(FundsDeposited))]
pub struct AuditLog {
    pub entries: Vec<AuditEntry>,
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
            correlation_id: ctx.metadata.correlation_id.clone(),
            action: format!("Deposited {} to account {}", event.amount, ctx.aggregate_id),
        });
    }
}
```

Projection handlers use the same metadata type as the store for that repository.

## Correlation and Causation

Track event relationships for debugging and workflows:

- **Correlation ID**: Groups all events from a single user request
- **Causation ID**: Points to the event that triggered this one

```rust,ignore
// In a reactor, where `ctx` is the context of the event being handled
let follow_up_metadata = EventMetadata {
    correlation_id: ctx.metadata.correlation_id.clone(),
    causation_id: Some(ctx.event_id.to_string()),
    user_id: "system".to_string(),
    timestamp: Utc::now(),
};
```

## Unit Metadata

If you don't need metadata, use `()`:

```rust,ignore
let store: inmemory::Store<String, ()> = inmemory::Store::new();

repository
    .create::<Account>(&id, &())
    .execute(&OpenAccount { initial_balance: 0 })
    .await?;
```

Projections with `type Metadata = ()` can ignore `ctx.metadata`.

## Metadata vs Event Data

| Put in Metadata | Put in Event |
|-----------------|--------------|
| Who did it (user ID) | What happened (domain facts) |
| When (timestamp) | Domain-relevant times (due date) |
| Request tracing (correlation) | Business identifiers |
| Infrastructure context | Domain context |

Events should be understandable without metadata. Metadata enhances observability.

## Example: Multi-Tenant Filtering

Metadata enables tenant-scoped projections. With `type Metadata = TenantMetadata` on `Projection`, the handler can filter by tenant:

```rust,ignore
impl ApplyProjection<OrderPlaced> for TenantDashboard {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &OrderPlaced,
    ) {
        if ctx.metadata.tenant_id == self.tenant_id {
            self.order_count += 1;
            self.total_revenue += event.total;
        }
    }
}
```

If each tenant needs its own projection instance, [implement `Projection` by hand](../core-traits/projections.md#when-to-implement-projection-manually) with `InstanceId = String`, and store the tenant ID in `init` so that the handler can compare it.

## Next

[Custom Stores](custom-stores.md) — Implementing your own persistence layer
