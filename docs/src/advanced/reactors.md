# Reactors

A **reactor** does something in response to saved events, such as sending an email, publishing to a message broker, or sending a command to another aggregate. A [subscription](subscriptions.md) keeps a read model up to date; a reactor has side effects.

## Coordinating Two Aggregates

A command changes one aggregate. When a change to one should lead to a change in another, use a reactor: it waits for the first aggregate's event, then sends a command to the second.

Here, each order needs a shipment. Derive `Reactor` to choose the events, and implement `React<E>` to handle each one:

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

## The Reactor Derive

| Attribute | Required | Description |
|-----------|----------|-------------|
| `kind = "name"` | Yes | The name that its progress is saved under |
| `events(E1, E2, ...)` | Yes | The events to react to |
| `metadata = Type` | No | The store's metadata type (default: `()`) |
| `aggregate_id = Type` | No | The store's ID type (default: `String`) |

Never change a reactor's `kind`. Under a new name it has no saved progress, so it would start from the first event and repeat every side effect. That is why it has no default.

## Running Several Side by Side

To run the same reactor several times, such as once for each URL that wants to hear about orders, mark the field that tells them apart:

```rust,ignore
#[derive(Reactor)]
#[reactor(kind = "webhook", events(OrderPlaced))]
struct Webhook {
    #[reactor(instance_id)]
    url: String,
    client: HttpClient,
}
```

Each one saves its own progress, under its `kind` and its instance ID. Without the marker, they would share their progress, and one could miss events after a restart. Like `kind`, an instance ID must never change.

If it takes several values to tell them apart, put them in a struct and mark that. Leave out anything that you might change later, such as a timeout.

## Choosing Events in Another Way

To choose events by anything other than their type, implement `Reactor` yourself. `filters` offers the same choices as [a projection's](../core-traits/projections.md). This reactor follows one customer:

```rust,ignore
impl Reactor for VipOrders {
    type AggregateId = String;
    type Metadata = ();
    type InstanceId = String;

    const KIND: &'static str = "vip-orders";

    fn instance_id(&self) -> &String {
        &self.customer_id
    }

    fn filters<S>(customer_id: &String) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        reactor::Filters::new().events_for::<Customer>(customer_id)
    }
}
```

`filters` only receives the instance ID, so that what a reactor follows always matches the progress it has saved.

To follow many customers, use one reactor for all of them instead, and check `ctx.aggregate_id` where they need different treatment.

## Starting a Reactor

A reactor's `start()` doesn't wait for old events to be handled. By default, a reaction is retried until it succeeds, so one old event that keeps failing would otherwise stop your application from starting.

If something depends on the old events having been handled, wait with `caught_up()`:

```rust,ignore
let reactor = repository.react(Fulfillment).start().await?;

match tokio::time::timeout(Duration::from_secs(30), reactor.caught_up()).await {
    Ok(result) => result?,
    Err(_) => tracing::warn!("still fulfilling old orders"),
}
```

It covers the events that were committed before the reactor started. For later ones, use a [token](subscriptions.md#read-your-writes-consistency). Giving up on waiting leaves the reactor running, and you can call `caught_up()` again. If the reactor fails first, it returns `subscription::WaitError::Stopped`, and `stop()` returns the reason.

Keep the handle for as long as the reactor should run, because dropping it stops the reactor.

## Handling an Event Twice

A reactor can receive the same event more than once, for example if it stops after sending an email but before saving its checkpoint. So **every reaction must be safe to repeat**:

- **For a command**, make a repeat harmless. In the example, a shipment has the same ID as its order, so the second `create` fails with `AlreadyExists`, and the reactor treats that as success.
- **For another service**, pass `ctx.event_id` as the idempotency key if it accepts one. The ID is the same on every delivery. If one event causes several calls, add the name of each call to its key.

How many events are repeated after a crash depends on the [snapshot policy](snapshots.md#snapshot-policies). With `Every(100)`, it can be up to 100. Shutting down with `stop()` saves a checkpoint first, so no event that the reactor has finished with is repeated. The exception is `Never`, which doesn't save any.

Without `with_checkpoints`, a reactor starts again from the first event each time.

If several copies of your application start the same reactor, each copy reacts to every event. Run it in only one of them.

## Handling Failures

`react` returns one of two failures:

| Failure | Use for | What happens |
|---------|---------|--------------|
| `Failure::retry` | Problems that should pass, such as a timeout | Tried again after a delay. Later events wait |
| `Failure::fatal` | Problems that need a person, such as a rejected password | The reactor stops |

By default, retries never run out. Use `with_retry` to change the delays or set a limit, after which the reactor stops.

Each failed reaction is logged as a warning, with the reactor's `kind`, the event's ID and the number of attempts so far. That is how to notice a reactor that keeps retrying: it's still running, so `stopped()` doesn't return.

Your application carries on when a reactor stops, so [watch for it](subscriptions.md#noticing-a-failure).

## Next

[Custom Stores](custom-stores.md) — Implementing your own persistence layer
