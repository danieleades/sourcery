# Optimistic Concurrency

When multiple processes or threads write to the same aggregate simultaneously, you risk
losing updates. Optimistic concurrency control detects these conflicts by checking that
the stream version hasn't changed between loading the aggregate and committing new events.

## Default Behaviour

Version checking is performed on every write, and cannot be turned off.

```rust,ignore
use sourcery::{Repository, event::inmemory};

let store: inmemory::Store<String, ()> = inmemory::Store::new();
let repo = Repository::new(store);
```

## Error Types

Each operation has its own error type, with only the failures that it can have:

| Operation | Error | `Rejected` and `Store` | `AlreadyExists` | `NotFound` | `Conflict` and `Load` |
|---|---|---|---|---|---|
| `create` | `command::CreateError` | ✓ | ✓ | | |
| `update` | `command::UpdateError` | ✓ | | ✓ | ✓ |
| `upsert` | `command::UpsertError` | ✓ | | | ✓ |

`update` and `upsert` return `Conflict(conflict)` if the stream version changed between
loading and committing:

```rust,ignore
use sourcery::command;

// Ensure stream exists first
repo.create::<MyAggregate>(&id, &metadata).execute(&create).await?;

match repo
    .update::<MyAggregate>(&id, &metadata)
    .execute(&command)
    .await
{
    Ok(()) => println!("Success!"),
    Err(command::UpdateError::Conflict(conflict)) => {
        println!(
            "Conflict: expected version {:?}, actual {:?}",
            conflict.expected,
            conflict.actual
        );
    }
    Err(e) => println!("Other error: {e}"),
}
```

For an `upsert`, that includes another writer creating the stream first. In that case
`conflict.expected` is `None`.

`create` doesn't load anything, and returns `command::CreateError::AlreadyExists` if the stream
exists, even if another writer created it a moment ago. Retrying couldn't help, so `create`
has no `retry_conflicts`.

## Handling Conflicts

The most common pattern for handling conflicts is to **retry** the operation.

Call `retry_conflicts` on an `update` or `upsert` to do this:

```rust,ignore
repo.update::<MyAggregate>(&id, &metadata)
    .retry_conflicts(3)
    .execute(&command)
    .await?;
```

Each retry loads fresh state from the event store, so business rules are always validated
against the current aggregate state.

`max_retries` controls how many *retries after the first attempt* are allowed, so the
operation is attempted up to `max_retries + 1` times total.

## Commands That Always Apply

Some commands don't depend on current state, such as adding stock. They can still
conflict with another writer, so use `retry_conflicts` for them too, with enough
retries for the contention you expect.

## How It Works

1. When loading an aggregate, the repository records the current stream version
2. When committing, it passes the expected version to the event store
3. The store checks if the actual version matches the expected version
4. If they differ, the store returns an `event::ConcurrencyConflict` error

The `inmemory::Store` supports this via its `stream_version()` method and the `expected_version` parameter on `commit_events_optimistic()`.

## Example

See [`examples/optimistic_concurrency.rs`](https://github.com/danieleades/sourcery/blob/main/examples/optimistic_concurrency.rs)
for a complete working example demonstrating:

- Basic optimistic concurrency usage
- Conflict detection with concurrent modifications
- Retry patterns for handling conflicts
- Business rule enforcement with fresh state
