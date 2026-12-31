# Comparison with Other Libraries

This page compares Sourcery with other event-sourcing libraries for Rust. It was last checked in December 2026, against the versions in the table.

| Library | A command can change | Event processing | Databases | Licence |
|---------|----------------------|---------------------------|-----------|---------|
| Sourcery | One aggregate | Subscriptions and reactors, which can resume after a restart | PostgreSQL | AGPL-3.0 or commercial |
| [`cqrs-es`](https://github.com/serverlesstechnology/cqrs) 0.5 | One aggregate | Queries, called after each commit | PostgreSQL, MySQL, DynamoDB; SQLite from [another project](https://crates.io/crates/sqlite-es) | Apache-2.0 |
| [`disintegrate`](https://github.com/disintegrate-es/disintegrate) 4.0 | Whatever its query covers | Listeners, which resume after a restart | PostgreSQL | MIT |
| [`eventcore`](https://github.com/jwilger/eventcore) 2.2 | Several streams | Projectors, which can resume after a restart | PostgreSQL, SQLite | MIT |
| [`esrs`](https://github.com/primait/event_sourcing.rs) 0.20 | One aggregate | Handlers, called during or after each commit | PostgreSQL | MIT or Apache-2.0 |
| [`eventually`](https://github.com/get-eventually/eventually-rs) 0.5, unreleased | One aggregate | None built in | PostgreSQL | MIT |

## What Sourcery Offers

- **Creation and update events are checked at compile time.** An aggregate declares which events can create it and which can update it. A command handler can't return the wrong kind. See [Aggregates](../essentials/aggregates.md#creation-and-update-events).
- **Events are separate structs.** Several aggregates can share one, and a projection can combine events from any of them. In `cqrs-es` and `esrs`, an aggregate has a single event type, usually an enum, and queries or handlers belong to one aggregate.
- **Read models can be updated continuously in memory.** [Subscriptions](../essentials/subscriptions.md) also support [read-your-writes consistency](../advanced/read-your-writes.md).
- **Reactors resume after a restart.** With [checkpoints](../essentials/reactors.md#checkpoints), they continue from the last event that they processed.
- **PostgreSQL subscriptions don't miss events from concurrent transactions.** Transactions can commit in a different order from their events' positions, so a subscription that only looks for higher positions can miss some. Sourcery [accounts for this](how-it-works.md#event-ordering-in-postgresql), as does `disintegrate`.
- **Concurrency checks can't be disabled.** See [Optimistic Concurrency](../advanced/optimistic-concurrency.md).
- **Event versioning uses serde**, with attributes or [conversions between versions](../advanced/event-versioning.md). `cqrs-es` and `esrs` have upcasters, which transform the stored JSON before it's deserialised.

## When to Choose Another Library

- **You use SQLite, MySQL or DynamoDB.** Sourcery only has a PostgreSQL store, although you can [write your own](custom-stores.md). `cqrs-es` supports all three, and `eventcore` supports SQLite.
- **You need atomic commands across several streams.** `eventcore` and `disintegrate` are designed for this. In Sourcery, a command changes one aggregate, and a [reactor](../essentials/reactors.md#coordinate-aggregates) updates others afterwards.
- **You need a permissive licence.** All the others here have one. Sourcery is AGPL-3.0, with a [commercial licence](https://github.com/danieleades/sourcery/blob/main/LICENSING.md) that is free for many users.
- **You want SQL read models that are updated in the same transaction as the events.** `esrs` supports this. In Sourcery, a [reactor updates them](../advanced/sql-read-models.md) shortly afterwards.
- **You run several instances of your application, and want the library to choose which one processes events.** `disintegrate` and `eventcore` use database locks for this. With Sourcery, a reactor runs in every instance that starts it.
- **You want command handlers to call services.** In `cqrs-es`, handlers are async and have access to your services. In Sourcery, you [call the service before executing the command](../essentials/commands.md#call-external-services).
- **You need a stable API.** Sourcery hasn't reached 1.0, and releases still include breaking changes.

See [Design Decisions](design-decisions.md) for the reasoning behind Sourcery's approach.
