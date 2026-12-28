# Optimistic Concurrency

When multiple processes or threads write to the same aggregate simultaneously, you risk
losing updates. Optimistic concurrency control detects these conflicts by checking that
the stream version hasn't changed between loading the aggregate and committing new events.

## Default Behaviour

Version checking is performed on every write, and cannot be turned off.

```rust,ignore
use sourcery::{Repository, store::inmemory};

let store: inmemory::Store<String, ()> = inmemory::Store::new();
let repo = Repository::new(store);
```

## Error Types

`update` returns
`CommandError::Concurrency(conflict)` if the stream version changed between
loading and committing:

```rust,ignore
use sourcery::repository::CommandError;

// Ensure stream exists first
repo.create::<MyAggregate, CreateCommand>(&id, &create, &metadata).await?;

match repo
    .update::<MyAggregate, MyCommand>(&id, &command, &metadata)
    .await
{
    Ok(()) => println!("Success!"),
    Err(CommandError::Concurrency(conflict)) => {
        println!(
            "Conflict: expected version {:?}, actual {:?}",
            conflict.expected,
            conflict.actual
        );
    }
    Err(e) => println!("Other error: {e}"),
}
```

## Handling Conflicts

The most common pattern for handling conflicts is to **retry** the operation.

The repository provides a helper for this: `update_with_retry`.

```rust,ignore
use sourcery::repository::RetryResult;

let attempts: RetryResult<MyAggregate, MyStore> =
    repo.update_with_retry::<MyAggregate, MyCommand>(&id, &command, &metadata, 3).await?;
println!("Succeeded after {attempts} attempt(s)");
```

`update_with_retry` retries existing-stream commands. Use `create` for
the initial command.

Each retry loads fresh state from the event store, so business rules are always validated
against the current aggregate state.

`max_retries` controls how many *retries after the first attempt* are allowed, so the
operation is attempted up to `max_retries + 1` times total.

## Commands That Always Apply

Some commands don't depend on current state, such as adding stock. They can still
conflict with another writer, so use `update_with_retry` for them too, with enough
retries for the contention you expect.

## How It Works

1. When loading an aggregate, the repository records the current stream version
2. When committing, it passes the expected version to the event store
3. The store checks if the actual version matches the expected version
4. If they differ, the store returns a `ConcurrencyConflict` error

The `inmemory::Store` supports this via its `stream_version()` method and the `expected_version` parameter on `commit_events_optimistic()`.

## Example

See [`examples/optimistic_concurrency.rs`](https://github.com/danieleades/sourcery/blob/main/examples/optimistic_concurrency.rs)
for a complete working example demonstrating:

- Basic optimistic concurrency usage
- Conflict detection with concurrent modifications
- Retry patterns for handling conflicts
- Business rule enforcement with fresh state
