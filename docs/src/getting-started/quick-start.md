# Quick Start

This example is a small bank. You can open an account, withdraw money, and see the total balance of all accounts. To run it, clone the repository and use `cargo run --example quickstart`.

```rust,ignore
{{#include ../../../examples/quickstart.rs:imports}}
```

## 1. Define the Events

Each event is a struct, named in the past tense:

```rust,ignore
{{#include ../../../examples/quickstart.rs:events}}
```

`kind` is the name that the event is stored under.

## 2. Define the Aggregate

An aggregate holds the current state, which is built by applying its events in order:

```rust,ignore
{{#include ../../../examples/quickstart.rs:aggregate}}
```

The events are in two lists. Those in `create(...)` can create an account, and those in `events(...)` can update one that exists.

## 3. Handle Commands

A command is a request to change an aggregate. Its handler returns events, or an error if the command isn't allowed.

`HandleCreate` is for commands that create an aggregate:

```rust,ignore
{{#include ../../../examples/quickstart.rs:open}}
```

`Handle` is for commands on an existing one. This handler rejects a withdrawal that is larger than the balance:

```rust,ignore
{{#include ../../../examples/quickstart.rs:withdraw}}
```

Handlers don't change the state themselves. The aggregate changes when the returned events are applied.

The compiler enforces some of the rules for you. `handle_create` can only return an event from the `create(...)` list, and `handle` can only return events from the `events(...)` list. If the `Withdraw` handler tried to return `AccountOpened`, it wouldn't compile.

## 4. Define the Metadata

Metadata is stored with every event. It's used for information about the request, such as which user made it:

```rust,ignore
{{#include ../../../examples/quickstart.rs:metadata}}
```

## 5. Define a Projection

A projection is a read model that is built from events. Unlike an aggregate, it can use events from many aggregates. This one adds up the balances of all accounts:

```rust,ignore
{{#include ../../../examples/quickstart.rs:projection}}
```

## 6. Put It Together

A `Repository` loads and stores aggregates, and loads projections. This one uses an in-memory event store:

```rust,ignore
{{#include ../../../examples/quickstart.rs:main}}
```

This prints `Total balance: 70`.

## Next Steps

- [What Is Event Sourcing?](event-sourcing.md) explains the concepts.
- [Aggregates](../essentials/aggregates.md) and [Commands](../essentials/commands.md) cover these steps in more detail.
- [PostgreSQL](../essentials/postgresql.md) shows how to store events in a database.
