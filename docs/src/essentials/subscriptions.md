# Subscriptions

A subscription keeps a [projection](projections.md) in memory and updates it as new events are stored. Reading it doesn't need to query the event store.

```rust,ignore
{{#include ../../../examples/guide/src/subscriptions.rs:subscribe}}
```

`start()` returns once the projection includes all existing events. The projection must implement `Clone`.

Keep the returned value for as long as you need the subscription. Dropping it stops the subscription.

## Load or Subscribe?

| | `load_projection` | `subscribe` |
|---|---|---|
| Cost of each read | Reads all of the relevant events | Copies the projection from memory |
| Consistency | Always up to date | Eventually consistent. You can [wait for a specific write](../advanced/read-your-writes.md) |
| Suitable for | Occasional queries | Frequent queries |

A subscription is rebuilt from the first event each time your application starts. If that takes too long, [use snapshots](../advanced/snapshots.md#projections).

## Receive Updates

`updates()` returns the current state, and a stream of later ones:

```rust,ignore
{{#include ../../../examples/guide/src/subscriptions.rs:updates}}
```

`next()` is from the `tokio-stream` crate. If several events arrive before you read the next update, you only receive the latest state. To process every event, use a [reactor](reactors.md).

## Stop a Subscription

```rust,ignore
{{#include ../../../examples/guide/src/subscriptions.rs:stop}}
```

## Handle Failures

Subscriptions and [reactors](reactors.md) run in background tasks. If one fails, for example because an event can't be deserialised, it stops but your application keeps running. Use `stopped()` to detect this:

```rust,ignore
{{#include ../../../examples/reactor_failure.rs:stopped}}
```

Here the application exits if either the server or the reactor stops. `stop()` then shuts the reactor down, and returns the error if it had failed. For the complete program, run `cargo run --example reactor_failure`.
