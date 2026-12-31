# Aggregates

An aggregate is an entity that has its own events and business rules, such as an account or an order. Its state is rebuilt from its events each time it's loaded.

The examples in this guide use a bank with more features than the one in the quick start.

## Define the Events

```rust,ignore
{{#include ../../../examples/guide/src/bank.rs:events}}
```

- Name events in the past tense, and prefer specific events such as `AddressCorrected` to general ones such as `AccountUpdated`.
- Don't include the aggregate's ID. It's stored alongside the event.
- Don't change an event's `kind` once you have stored events with it. To change its fields, see [Event Versioning](../advanced/event-versioning.md).

## Define the Aggregate

```rust,ignore
{{#include ../../../examples/guide/src/bank.rs:aggregate}}
```

An aggregate only needs the state that its command handlers use. `Account` doesn't store the owner, because no command depends on it. The owner is still in the event, for [projections](projections.md#one-instance-per-aggregate) and [reactors](reactors.md) to use.

`create` and `apply` can't return an error, because the event has already been stored. They should be deterministic, so don't read the clock or generate random values in them.

## Creation and Update Events

The two lists define where in an aggregate's history each event can occur:

| The event can occur | List it in | Implement |
|---|---|---|
| Only as the first event | `create(...)` | `Create` |
| Only after the first event | `events(...)` | `Apply` |
| In either place | Both | Both |

This is checked at compile time. A handler that creates an aggregate can only return an event from `create(...)` first, and a handler that updates one can only return events from `events(...)`. As a result, an account's first event is always `AccountOpened`, and there is never a second one.

If any event can come first, leave out `create(...)` and derive `Default`:

```rust,ignore
{{#include ../../../examples/guide/src/commands.rs:any_first}}
```

Every event that has been stored for an aggregate must be listed, including ones that are [no longer used](../advanced/event-versioning.md#remove-an-event).

## Load an Aggregate

```rust,ignore
{{#include ../../../examples/guide/src/commands.rs:load}}
```

This returns `None` if there are no events for that ID.

## Attributes

| Attribute | Required | Description |
|-----------|----------|-------------|
| `kind = "name"` | Yes | The name that the aggregate's events are stored under. It must not change |
| `id = Type` | Yes | The type of the aggregate's ID |
| `create(E1, E2)` | No | Events that can create the aggregate |
| `events(E1, E2)` | Unless `create` lists them all | Events that can update the aggregate |
| `derives(T1, T2)` | No | Additional traits to derive for the generated event enums. The test helpers need `Debug` and `PartialEq` |
| `event_enum = "Name"` | No | The name of the generated event enum. The default is the aggregate's name followed by `Event` |

The derive generates an enum of the aggregate's events, which is `AccountEvent` here. Handlers use `.into()` to convert to it. [Manual Implementations](../reference/manual-implementations.md) shows the generated code.
