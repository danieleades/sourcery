# How Sourcery Compares

Several Rust libraries do event sourcing, and they make different choices. This page is to help you pick one. It was last checked in December 2026, against the versions listed below.

| Library | A command can change | Read models and reactions | Databases | Licence |
|---------|----------------------|---------------------------|-----------|---------|
| Sourcery | One aggregate | Subscriptions and reactors, which can resume after a restart | PostgreSQL | AGPL-3.0 or commercial |
| [`cqrs-es`](https://github.com/serverlesstechnology/cqrs) 0.5 | One aggregate | Queries, called after each commit | PostgreSQL, MySQL, DynamoDB; SQLite from [another project](https://crates.io/crates/sqlite-es) | Apache-2.0 |
| [`disintegrate`](https://github.com/disintegrate-es/disintegrate) 4.0 | Whatever its query covers | Listeners, which resume after a restart | PostgreSQL | MIT |
| [`eventcore`](https://github.com/jwilger/eventcore) 2.2 | Several streams | Projectors, which can resume after a restart | PostgreSQL, SQLite | MIT |
| [`esrs`](https://github.com/primait/event_sourcing.rs) 0.20 | One aggregate | Handlers, called during or after each commit | PostgreSQL | MIT or Apache-2.0 |
| [`eventually`](https://github.com/get-eventually/eventually-rs) 0.5, unreleased | One aggregate | None built in | PostgreSQL | MIT |

## What Sourcery Offers

- **Events are separate structs.** Several aggregates can share one, and a projection can combine events from any of them. If you already have an enum of events, you can [use that instead](../derive-macros/manual-implementation.md#using-an-existing-event-enum). In `cqrs-es` and `esrs`, an aggregate has a single event type, usually an enum, and queries or handlers belong to one aggregate.
- **Read models can stay up to date in memory.** [Subscriptions](../advanced/subscriptions.md) do this, and can wait until they include a write you just made.
- **Reactors resume where they stopped.** With [checkpoints](../advanced/reactors.md), a restart doesn't lose events.
- **PostgreSQL subscriptions don't skip events when writes overlap.** With automatic numbering, a later event can be committed before an earlier one, and a simple reader never sees the earlier one. Sourcery waits until it's safe to move on. `disintegrate` also guards against this.
- **Conflicting writes are always detected.** See [Optimistic Concurrency](../advanced/optimistic-concurrency.md).
- **Old events are read with serde**, using its attributes or [conversions](../advanced/event-versioning.md). `cqrs-es` and `esrs` have upcasters, which change the stored JSON before it is decoded.

## When to Choose Something Else

- **You use SQLite, MySQL or DynamoDB.** Sourcery only has a PostgreSQL store, although you can [write your own](../advanced/custom-stores.md). `cqrs-es` supports all three, and `eventcore` supports SQLite.
- **A command must change several streams together, or not at all.** `eventcore` and `disintegrate` are designed for this. In Sourcery, a command changes one aggregate, and a [reactor](../advanced/reactors.md#coordinating-two-aggregates) updates others afterwards.
- **You need a permissive licence.** All the others here have one. Sourcery is AGPL-3.0, with a [commercial licence](https://github.com/danieleades/sourcery/blob/main/LICENSING.md) that is free for many users.
- **You want SQL read models that are updated in the same transaction as the events.** `esrs` can do this. In Sourcery, they are updated shortly after.
- **You run several copies of your application, and want the library to choose which one handles events.** `disintegrate` and `eventcore` use database locks for this. Sourcery runs a reactor in every copy that starts it.
- **You want command handlers to call services themselves.** In `cqrs-es`, handlers are async and are given your services. In Sourcery, you [call the service first](../core-traits/commands.md#calling-a-service).
- **You need a stable API.** Sourcery is before 1.0, and releases still make breaking changes.

See [Design Decisions](design-decisions.md) for the reasons behind Sourcery's choices.
