# Reactors

A **reactor** does something in response to saved events, such as sending an email, publishing to a message broker, or sending a command to another aggregate. A [subscription](subscriptions.md) keeps a read model up to date; a reactor has side effects.

## Coordinating Two Aggregates

A command changes one aggregate. When a change to one should lead to a change in another, use a reactor: it waits for the first aggregate's event, then sends a command to the second.

Here, each order needs a shipment. Implement `Reactor` to choose the events, and `React<E>` to handle each one:

```rust,ignore
{{#include ../../../examples/coordination.rs:reactor}}
```

Then start it. Saving checkpoints lets it carry on from where it was after a restart:

```rust,ignore
{{#include ../../../examples/coordination.rs:start}}
```

Run the whole example with `cargo run --example coordination`. For PostgreSQL, use `snapshot::postgres::Store` for the checkpoints.

The two changes aren't made together. For a moment there is an order without a shipment, and other code can see that. If a later step can fail, undo the earlier ones with another command. The [storefront example](https://github.com/danieleades/sourcery/tree/main/examples/storefront) does this: it cancels an order, and releases its stock, if the payment fails.

If the two changes must never be seen apart, consider making them one aggregate, or see [how Sourcery compares](../reference/comparison.md#when-to-choose-something-else) with libraries that can write several streams at once.

## Handling an Event Twice

A reactor can receive the same event more than once, for example if it stops after sending an email but before saving its checkpoint. So **every reaction must be safe to repeat**:

- **For a command**, make a repeat harmless. In the example, a shipment has the same ID as its order, so the second `create` fails with `AlreadyExists`, and the reactor treats that as success.
- **For another service**, pass `ctx.event_id` as the idempotency key if it accepts one. The ID is the same on every delivery. If one event causes several calls, add the name of each call to its key.

Without `with_checkpoints`, a reactor starts again from the first event each time.

If several copies of your application start the same reactor, each copy reacts to every event. Run it in only one of them.

## Handling Failures

`react` returns one of two failures:

| Failure | Use for | What happens |
|---------|---------|--------------|
| `Failure::retry` | Problems that should pass, such as a timeout | Tried again after a delay. Later events wait |
| `Failure::fatal` | Problems that need a person, such as a rejected password | The reactor stops |

By default, retries never run out. Use `with_retry` to change the delays or set a limit, after which the reactor stops.

Your application carries on when a reactor stops, so [watch for it](subscriptions.md#noticing-a-failure).

## Next

[Custom Stores](custom-stores.md) — Implementing your own persistence layer
