# Metadata

Metadata is information about the request that caused an event, such as the user who made it. It's stored with each event, but separately from the event's own data.

You define the metadata type, and all events in a store use the same one:

```rust,ignore
{{#include ../../../examples/guide/src/bank.rs:metadata}}
```

It's a type parameter of the store:

```rust,ignore
{{#include ../../../examples/guide/src/bank.rs:bank}}
```

Create a value for each request, and pass it to every [command](commands.md):

```rust,ignore
{{#include ../../../examples/guide/src/commands.rs:request}}
```

If you don't need metadata, use `()`.

## Metadata or Event Data?

| Metadata | Event data |
|----------|------------|
| The user who made the request | What was ordered, and for whom |
| Request and trace IDs | When a payment is due |
| The application version | The price at the time of the order |

Aggregates can't read metadata. If a business rule depends on a value, include it in the command and the event.

## Read Metadata

[Projections](projections.md) and [reactors](reactors.md) can read it from `ctx.metadata`. Specify its type in the derive:

```rust,ignore
{{#include ../../../examples/guide/src/commands.rs:ctx_metadata}}
```

## Correlate Events

If a reactor executes a command, copy the request ID from the original event. You can then find every event that resulted from the same request:

```rust,ignore
{{#include ../../../examples/guide/src/reactors.rs:same_request}}
```

To record which event directly caused another, add a field for the causing event's ID and set it from `ctx.event_id`.
