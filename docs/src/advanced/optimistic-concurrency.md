# Optimistic Concurrency

Two requests may try to change the same aggregate at the same time. To prevent one from overwriting the other's decision, Sourcery checks that no events have been added since the aggregate was loaded. If there are any, the command fails with a conflict.

```d2
shape: sequence_diagram

A: Request A
Store: Event store
B: Request B

Store -> A: "balance 100, version 7"
Store -> B: "balance 100, version 7"
A -> Store: "withdraw 80, expecting version 7"
Store -> A: "stored as version 8"
B -> Store: "withdraw 80, expecting version 7"
Store -> B: "conflict"
```

In this example, each withdrawal is allowed on its own, but together they would overdraw the account. The check applies to every command, and can't be disabled.

## Retry After a Conflict

In most cases, the best response to a conflict is to execute the command again:

```rust,ignore
{{#include ../../../examples/guide/src/optimistic_concurrency.rs:retry}}
```

Each retry reloads the aggregate, so the handler checks the command against the latest state. With `retry_conflicts(3)`, there are up to four attempts in total.

Commands that don't depend on the current state, such as deposits, can also conflict.

## Handle Errors

```rust,ignore
{{#include ../../../examples/guide/src/optimistic_concurrency.rs:errors}}
```

`create`, `update` and `upsert` each have their own error type, with only the errors that can occur:

| Variant | Cause | `CreateError` | `UpdateError` | `UpsertError` |
|---|---|---|---|---|
| `Rejected` | The handler returned an error | ✓ | ✓ | ✓ |
| `AlreadyExists` | An aggregate with this ID exists | ✓ | | |
| `NotFound` | No aggregate with this ID exists | | ✓ | |
| `Conflict` | Another command changed the aggregate first | | ✓ | ✓ |
| `Load` | The aggregate couldn't be loaded | | ✓ | ✓ |
| `Store` | The new events couldn't be stored | ✓ | ✓ | ✓ |

`create` doesn't have `retry_conflicts`. If another request has created an aggregate with the same ID, a retry would fail as well.

For a complete program, run `cargo run --example optimistic_concurrency --features test-util`.
