# Reactors

A reactor performs side effects when events are stored, such as sending an email, calling a service or executing another command.

```rust,ignore
{{#include ../../../examples/guide/src/reactors.rs:reactor}}
```

Start it when your application starts:

```rust,ignore
{{#include ../../../examples/guide/src/reactors.rs:start}}
```

The reactor runs in the background until you call `stop()` or drop the returned value. You should also [handle failures](subscriptions.md#handle-failures).

## Checkpoints

A checkpoint records which events a reactor has processed, so that it can resume from there after a restart. The example above stores checkpoints in memory. In production, [store them in PostgreSQL](postgresql.md#checkpoints-and-snapshots).

`Policy::Always` saves a checkpoint after every event, and `Policy::Every(100)` after every 100 events. If you don't call `with_checkpoints`, the reactor processes all events again each time it starts.

## Idempotency

Events are delivered *at least once*. If your application crashes after processing an event but before saving the checkpoint, the reactor receives that event again when it restarts. Processing an event twice must therefore have the same effect as processing it once:

- **When calling a service**, use `ctx.event_id` as the idempotency key, as in the example above. The ID is the same each time the event is delivered.
- **When executing a command**, make sure that executing it again has no effect, as in the example below.

Only run a reactor in one instance of your application. If several instances run it, each of them processes every event.

## Coordinate Aggregates

A command can only change one aggregate. If a change to one aggregate should lead to a change in another, use a reactor that executes a second command. This is sometimes called a process manager or saga.

```d2
direction: right

Account -> CardIssuer: AccountOpened
CardIssuer -> Card: IssueCard
```

This reactor issues a card for each new account:

```rust,ignore
{{#include ../../../examples/guide/src/reactors.rs:coordinate}}
```

The two aggregates are eventually consistent, so for a short time the account exists without a card. If a later step can fail, execute another command to reverse the earlier ones. In the [storefront example](https://github.com/danieleades/sourcery/tree/main/examples/storefront), an order is cancelled if its payment fails.

If two things must always be consistent with each other, they should be part of the same aggregate.

## Errors and Retries

A reactor returns one of two kinds of error:

| Error | Use it for | Result |
|-------|------------|--------|
| `Failure::retry` | Temporary problems, such as a timeout | The event is retried after a delay. Later events wait until it succeeds |
| `Failure::fatal` | Problems that a retry can't fix, such as invalid credentials | The reactor stops |

By default, there is no limit to the number of retries. Use `with_retry` to change the limit and the delays. Each failed attempt is [logged](subscriptions.md#logs-and-traces) as a warning, or as an error if the reactor won't try again.

## Wait for Existing Events

`start()` returns immediately, and the reactor processes existing events in the background. To wait until it has processed them, use `caught_up()`:

```rust,ignore
{{#include ../../../examples/guide/src/reactors.rs:caught_up}}
```

The reactor keeps running if the timeout expires.

## Run Multiple Instances

You may want to run the same reactor several times with different settings, such as once for each webhook URL. Mark the field that identifies each instance with `instance_id`:

```rust,ignore
{{#include ../../../examples/guide/src/reactors.rs:instances}}
```

Each instance has its own checkpoint. Without `instance_id`, they would share one, and could miss events after a restart.

If you need several fields to identify an instance, group them in a struct. Don't include settings that may change, because an instance with a new ID starts from the first event.

The instance ID must implement `Debug`, because it [appears in your logs](subscriptions.md#logs-and-traces).

## Change an Existing Reactor

A reactor resumes from its checkpoint even if you change which events it handles. If you add an event type, it only receives events of that type that are stored after the checkpoint. To process the older ones too, create a separate reactor.

If you change a reactor's `kind` or instance ID, it can't find its checkpoint, so it processes all events again.

## Attributes

| Attribute | Required | Description |
|-----------|----------|-------------|
| `kind = "name"` | Yes | The name that checkpoints are stored under |
| `events(E1, E2)` | Yes | The events to handle |
| `metadata = Type` | No | The store's metadata type. The default is `()` |
| `aggregate_id = Type` | No | The store's ID type. The default is `String` |

To handle events from specific aggregates only, see [Custom Filters](../advanced/custom-filters.md#reactors).
