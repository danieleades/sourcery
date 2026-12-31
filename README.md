# sourcery

[![Continuous integration](https://github.com/danieleades/sourcery/actions/workflows/CI.yml/badge.svg)](https://github.com/danieleades/sourcery/actions/workflows/CI.yml)
[![codecov](https://codecov.io/gh/danieleades/sourcery/graph/badge.svg?token=CteU2EuZf8)](https://codecov.io/gh/danieleades/sourcery)

Building blocks for pragmatic event-sourced systems in Rust.

```rust
use serde::{Deserialize, Serialize};
use sourcery::{Aggregate, Apply, Create, DomainEvent, Handle, Repository, event::inmemory};

// Events
#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.opened")]
struct AccountOpened { initial_deposit: u64 }

#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.withdrawn")]
struct FundsWithdrawn { amount: u64 }

// An aggregate, whose state is built from its events
#[derive(Aggregate)]
#[aggregate(kind = "account", id = String, create(AccountOpened), events(FundsWithdrawn))]
struct Account { balance: u64 }

impl Create<AccountOpened> for Account {
    fn create(event: &AccountOpened) -> Self {
        Self { balance: event.initial_deposit }
    }
}

impl Apply<FundsWithdrawn> for Account {
    fn apply(&mut self, event: &FundsWithdrawn) {
        self.balance -= event.amount;
    }
}

// A command, which produces events or an error
struct Withdraw { amount: u64 }

#[derive(Debug, thiserror::Error)]
#[error("insufficient funds")]
struct InsufficientFunds;

impl Handle<Withdraw> for Account {
    type Error = InsufficientFunds;

    fn handle(&self, command: &Withdraw) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        if command.amount > self.balance {
            return Err(InsufficientFunds);
        }
        Ok(vec![FundsWithdrawn { amount: command.amount }.into()])
    }
}

// Metadata, stored with each event
#[derive(Clone, Serialize, Deserialize)]
struct RequestInfo { user: String }

async fn withdraw(
    bank: &Repository<inmemory::Store<String, RequestInfo>>,
    account_id: &String,
    request: &RequestInfo,
) -> Result<(), Box<dyn std::error::Error>> {
    bank.update::<Account>(account_id, request)
        .execute(&Withdraw { amount: 30 })
        .await?;
    Ok(())
}
```

## Features

- **Checked at compile time.** You declare which events can create an aggregate and which can update it, and command handlers can't return the wrong kind.
- **Events are plain structs.** IDs and metadata are stored alongside them.
- **Projections** build read models from any combination of events, either [on demand](https://danieleades.github.io/sourcery/essentials/projections.html) or [continuously](https://danieleades.github.io/sourcery/essentials/subscriptions.html).
- **[Reactors](https://danieleades.github.io/sourcery/essentials/reactors.html)** call services or run commands in response to events, and resume after a restart.
- **[Optimistic concurrency](https://danieleades.github.io/sourcery/advanced/optimistic-concurrency.html)** detects conflicting writes.
- **[PostgreSQL](https://danieleades.github.io/sourcery/essentials/postgresql.html)** and in-memory stores, and [test helpers](https://danieleades.github.io/sourcery/essentials/testing.html).

## Documentation

- **[User guide](https://danieleades.github.io/sourcery/)**, including a [quick start](https://danieleades.github.io/sourcery/getting-started/quick-start.html)
- **[API documentation](https://docs.rs/sourcery/latest/sourcery/)**
- **[Comparison](https://danieleades.github.io/sourcery/reference/comparison.html)** with other Rust event-sourcing libraries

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
