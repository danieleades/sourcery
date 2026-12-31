# Commands

A command is a request to change an aggregate. The aggregate's handler checks whether the command is allowed, and returns the resulting events or an error.

## Handle a Command

Implement `Handle` for commands that update an existing aggregate:

```rust,ignore
{{#include ../../../examples/guide/src/bank.rs:withdraw}}
```

A handler can return no events (`vec![]`) if the command is valid but nothing needs to change. If it can never fail, use `!` as the error type.

Implement `HandleCreate` for commands that create an aggregate:

```rust,ignore
{{#include ../../../examples/guide/src/bank.rs:open}}
```

`Created` holds the first event, and any others that follow it:

```rust,ignore
{{#include ../../../examples/guide/src/commands.rs:several}}
```

## Execute a Command

```rust,ignore
{{#include ../../../examples/guide/src/commands.rs:execute}}
```

`request` is the [metadata](metadata.md) to store with the events.

There are three methods, depending on whether the aggregate should already exist:

| Method | If it doesn't exist | If it exists | Requires |
|--------|---------------------|--------------|----------|
| `create` | Creates it | Returns `AlreadyExists` | `HandleCreate` |
| `update` | Returns `NotFound` | Updates it | `Handle` |
| `upsert` | Creates it | Updates it | Both, with the same error type |

The events from one command are stored atomically, so either all of them are stored or none are. If another command changes the aggregate at the same time, `execute` returns a [conflict error](../advanced/optimistic-concurrency.md).

## Call External Services

Handlers are synchronous and can't call other services. If a command needs external data, such as a price, fetch it first and include it in the command:

```rust,ignore
{{#include ../../../examples/coordination.rs:command}}
```

If a command should have a side effect, such as charging a card, perform it in a [reactor](reactors.md) after the event is stored. This way, the side effect only happens if the command succeeds.

A command can only change one aggregate. To update another as a result, [use a reactor](reactors.md#coordinate-aggregates).
