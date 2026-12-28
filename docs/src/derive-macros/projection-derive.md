# The Projection Derive

`#[derive(Projection)]` generates a complete `Projection` implementation.

For common cases, `#[projection(events(...))]` also generates
`Projection::filters()` automatically.

## Basic Usage

```rust,ignore
use sourcery::{ApplyProjection, EventContext};

#[derive(Debug, Default, sourcery::Projection)]
#[projection(events(FundsDeposited, FundsWithdrawn))]
pub struct AccountSummary {
    totals: HashMap<String, i64>,
}

impl ApplyProjection<FundsDeposited> for AccountSummary {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &FundsDeposited,
    ) {
        *self.totals.entry(ctx.aggregate_id.clone()).or_default() += event.amount;
    }
}

impl ApplyProjection<FundsWithdrawn> for AccountSummary {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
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
| `kind = "name"` | kebab-case struct name | Projection identifier for snapshots |
| `events(E1, E2, ...)` | none | Auto-generate `Projection::filters()` with `.event::<E>()` calls |
| `id = Type` | `String` | Sets `Projection::Id` |
| `metadata = Type` | `()` | Sets `Projection::Metadata` |

## What Is Generated

Always:

```rust,ignore
impl Projection for MyProjection {
    const KIND: &'static str = "my-projection";
    type Id = String;
    type InstanceId = ();
    type Metadata = ();

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> Filters<S, Self>
    where
        S: EventStore<Id = Self::Id, Metadata = Self::Metadata>,
    {
        Filters::new()
    }
}
```

When `events(...)` is present, the generated `filters(...)` body becomes:

- `Filters::new().event::<Event1>()...`
- one `.event::<...>()` call per listed event type

## When to Go Manual

Manually implement `Projection` when you need:

- Several instances, such as one per customer. The derive always uses `InstanceId = ()` and reads every event of the listed types
- Dynamic filtering
- `event_for` / `events_for`
- Non-default initialisation
- Full control over filter construction

```rust,ignore
use sourcery::{ApplyProjection, Filters, Projection, store::EventStore};

#[derive(Debug, Default)]
pub struct AccountSummary {
    totals: HashMap<String, i64>,
}

impl Projection for AccountSummary {
    const KIND: &'static str = "account-summary";
    type Id = String;
    type InstanceId = ();
    type Metadata = ();

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> Filters<S, Self>
    where
        S: EventStore<Id = String, Metadata = ()>,
    {
        Filters::new()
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
