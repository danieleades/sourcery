# The Projection Derive

`#[derive(Projection)]` generates a complete `Projection` implementation.

For common cases, `events(...)` also generates `Projection::filters()`
automatically.

## Basic Usage

```rust,ignore
use sourcery::{ApplyProjection, EventContext};

#[derive(Debug, Default, sourcery::Projection)]
#[projection(kind = "account-summary", events(FundsDeposited, FundsWithdrawn))]
pub struct AccountSummary {
    totals: HashMap<String, i64>,
}

impl ApplyProjection<FundsDeposited> for AccountSummary {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &FundsDeposited,
    ) {
        *self.totals.entry(ctx.aggregate_id.clone()).or_default() += event.amount;
    }
}

impl ApplyProjection<FundsWithdrawn> for AccountSummary {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &FundsWithdrawn,
    ) {
        *self.totals.entry(ctx.aggregate_id.clone()).or_default() -= event.amount;
    }
}
```

That is the recommended default path.

## Attributes

| Attribute | Default | Description |
|-----------|---------|-------------|
| `kind = "name"` | Required | Identifies the projection's snapshots, so each projection needs its own. Change it when you [change how events are applied](../advanced/snapshots.md#changing-a-projection) |
| `events(E1, E2, ...)` | none | Auto-generate `Projection::filters()` with `.event::<E>()` calls |
| `aggregate = Type` | none | One instance per aggregate, reading only that aggregate's events |
| `aggregate_id = Type` | `String` | Sets `Projection::AggregateId` |
| `metadata = Type` | `()` | Sets `Projection::Metadata` |

## What Is Generated

Always:

```rust,ignore
impl Projection for MyProjection {
    const KIND: &'static str = "my-projection";
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        projection::Filters::new()
    }
}
```

When `events(...)` is present, the generated `filters(...)` body becomes:

- `projection::Filters::new().event::<Event1>()...`
- one `.event::<...>()` call per listed event type

## One Instance per Aggregate

By default, a projection has a single instance that reads every event of the listed types. Set `aggregate` to have one per aggregate instead:

```rust,ignore
#[derive(Debug, Default, sourcery::Projection)]
#[projection(kind = "account-balance", aggregate = Account, events(FundsDeposited, FundsWithdrawn))]
pub struct AccountBalance {
    balance: i64,
}

// Only reads events from account ACC-001
let account = repository
    .load_projection::<AccountBalance>(&"ACC-001".to_string())
    .await?;
```

`InstanceId` is the aggregate's ID type, and each event becomes an `event_for` filter. Listing an event that the aggregate doesn't have is a compile error.

Leave out `events(...)` to read all of the aggregate's events. This uses `events_for`, so implement `ApplyProjection<AccountEvent>` for the generated event enum.

## When to Go Manual

Manually implement `Projection` when you need:

- Instances that aren't one per aggregate, such as one that follows an order and its payment
- Dynamic filtering
- Non-default initialisation
- Full control over filter construction

```rust,ignore
use sourcery::{ApplyProjection, Projection, event, projection};

#[derive(Debug, Default)]
pub struct AccountSummary {
    totals: HashMap<String, i64>,
}

impl Projection for AccountSummary {
    const KIND: &'static str = "account-summary";
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        projection::Filters::new()
            .event::<FundsDeposited>()
            .event::<FundsWithdrawn>()
    }
}
```

## Loading

```rust,ignore
let projection = repository
    .load_projection::<AccountSummary>(&())
    .await?;
```
