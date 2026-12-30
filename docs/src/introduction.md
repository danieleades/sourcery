# Introduction

**sourcery** provides building blocks for pragmatic event-sourced systems in Rust. It keeps your domain types pure while giving you tools to rebuild state, project read models, and persist events through a pluggable store interface.

## When to Use Event Sourcing

Event sourcing shines when you need:

- **Complete audit trails** — every state change is recorded
- **Time travel** — reconstruct state at any point in history
- **Decoupled read models** — optimise queries independently of writes
- **Complex domain logic** — model behaviour as a sequence of facts

It adds complexity, so consider simpler approaches for CRUD-heavy applications with minimal business logic.

## What This Crate Provides

| Included | Not Included |
|----------|--------------|
| Traits and derive macros for aggregates, events and projections | Command bus |
| Repository for running commands, with conflict detection | Message broker, or a connector for one |
| [Subscriptions](advanced/subscriptions.md) that keep read models up to date | Scheduler for timed work |
| [Reactors](advanced/reactors.md) that act on events and coordinate aggregates | |
| [Snapshots](advanced/snapshots.md) for faster loading | |
| PostgreSQL store (optional), and an in-memory store for testing | Stores for other databases |
| [Test framework](testing/test-framework.md) (given-when-then) | |

The crate is intentionally minimal. You wire the repository into whichever pipeline you prefer—whether that's a web framework, actor system, or CLI tool.

If you're choosing between libraries, see [How Sourcery Compares](reference/comparison.md).

## A Taste of the API

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(kind = "account", id = String, events(FundsDeposited, FundsWithdrawn))]
pub struct Account {
    balance: i64,
}

impl Handle<Deposit> for Account {
    type Error = !;

    fn handle(&self, cmd: &Deposit) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![FundsDeposited { amount: cmd.amount }.into()])
    }
}
```

The derive macro generates the event enum and serialisation glue. You focus on domain behaviour.

## Next Steps

- [Event Sourcing Primer](concepts/event-sourcing-primer.md) — understand the core concepts
- [Quick Start](getting-started/quickstart.md) — build your first aggregate in 5 minutes
- [Core Traits](core-traits/aggregate.md) — deep dive into the API
