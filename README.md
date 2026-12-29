# sourcery

[![Continuous integration](https://github.com/danieleades/sourcery/actions/workflows/CI.yml/badge.svg)](https://github.com/danieleades/sourcery/actions/workflows/CI.yml)
[![codecov](https://codecov.io/gh/danieleades/sourcery/graph/badge.svg?token=CteU2EuZf8)](https://codecov.io/gh/danieleades/sourcery)

Building blocks for pragmatic event-sourced systems in Rust.

## Highlights

- **Domain-first API** – events are plain structs that implement `DomainEvent`; IDs and
  metadata live in an envelope rather than in your payloads.
- **Aggregate derive** – `#[derive(Aggregate)]` generates the event enum plus
  serialisation/deserialisation glue so command handlers stay focused on behaviour.
- **Repository orchestration** – `Repository` loads aggregates, executes commands via
  `Handle<C>` / `HandleCreate<C>`, and persists the resulting events in a single
  transaction.
- **Metadata-aware projections** – projections receive aggregate IDs, events, and metadata
  via `ApplyProjection`, enabling cross-aggregate correlation using causation, timestamps,
  or custom metadata.
- **Subscriptions and reactors** – keep read models up to date as events are saved, and act
  on events to call other services or coordinate aggregates.
- **PostgreSQL included** – with an in-memory store for demos/tests; implement the
  `event::Store` trait to plug in another database.

## Quick Look

```rust,ignore
use sourcery::{Apply, DomainEvent, Handle};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "bank.account.deposited")]
pub struct FundsDeposited { pub amount_cents: i64 }

#[derive(Debug, Default, sourcery::Aggregate)]
#[aggregate(id = String, events(FundsDeposited))]
pub struct Account { balance_cents: i64 }

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, event: &FundsDeposited) {
        self.balance_cents += event.amount_cents;
    }
}

pub struct DepositFunds { pub amount_cents: i64 }

impl Handle<DepositFunds> for Account {
    type Error = !;

    fn handle(&self, cmd: &DepositFunds) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![FundsDeposited { amount_cents: cmd.amount_cents }.into()])
    }
}
```

## Key Concepts

| Concept | Description |
|---------|-------------|
| **[Aggregates](https://danieleades.github.io/sourcery/core-traits/aggregate.html)** | Rebuild state from events and validate commands via `Apply<E>`, `Handle<C>`, and `HandleCreate<C>`. |
| **[Projections](https://danieleades.github.io/sourcery/core-traits/projections.html)** | Read models that replay events via `ApplyProjection<E>`, potentially across multiple aggregates. |
| **[Reactors](https://danieleades.github.io/sourcery/advanced/reactors.html)** | Act on saved events via `React<E>`, for example to call a service or send a command to another aggregate. |
| **[Repository](https://danieleades.github.io/sourcery/concepts/architecture.html)** | Orchestrates loading, command execution, and persistence in a single transaction. |
| **[event::Store](https://danieleades.github.io/sourcery/core-traits/stores.html)** | Trait defining the persistence boundary. Implemented for Postgres; implement it yourself for other databases. |

## Documentation

- **[Full documentation](https://danieleades.github.io/sourcery/)** — Conceptual guides and tutorials
- **[API docs](https://docs.rs/sourcery/latest/sourcery/)** — Type and trait reference
- **[How sourcery compares](https://danieleades.github.io/sourcery/reference/comparison.html)** — Design trade-offs vs other Rust event-sourcing crates

## Examples

| Example | Description |
|---------|-------------|
| [`quickstart`](examples/quickstart.rs) | Minimal aggregate + projection |
| [`inventory_report`](examples/inventory_report.rs) | Cross-aggregate projection |
| [`subscription_billing`](examples/subscription_billing.rs) | Real-world billing domain |
| [`read_your_writes`](examples/read_your_writes.rs) | Consistency tokens for live read models |
| [`coordination`](examples/coordination.rs) | Calling a service, and coordinating two aggregates |
| [`reactor_failure`](examples/reactor_failure.rs) | Shutting down when a reactor fails |
| [`versioned_events`](examples/versioned_events.rs) | Schema migration via serde |
| [`optimistic_concurrency`](examples/optimistic_concurrency.rs) | Conflict detection and retry |
| [`snapshotting`](examples/snapshotting.rs) | Aggregate snapshots for performance |
| [`storefront`](examples/storefront) | End-to-end storefront app with reactors, projections, snapshots, and tests |

```shell
cargo run --example quickstart
```

## Status

Pre-1.0. APIs will evolve as real-world usage grows. Feedback and contributions welcome!

## Licensing

Sourcery is free for most users, including in closed-source software. You can use it under the **AGPL v3.0**, or under a **commercial licence** that is free for individuals and organisations with revenue under $10M. There's nothing to sign or register. See [LICENSING.md](LICENSING.md).

---

*Was this useful? [Buy me a coffee](https://github.com/sponsors/danieleades/sponsorships?sponsor=danieleades&preview=true&frequency=recurring&amount=5)*
