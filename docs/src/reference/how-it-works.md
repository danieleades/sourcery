# How It Works

This page describes the internals of Sourcery. It may be useful when you're debugging a problem or [implementing an event store](custom-stores.md).

## Executing a Command

```d2
shape: sequence_diagram

App: Your application
Repo: Repository
Agg: Aggregate
Store: "event::Store"

App -> Repo: "update(id, metadata).execute(command)"
Repo -> Store: "load events"
Store -> Repo: "events, up to position 7" {style.stroke-dash: 3}
Repo -> Agg: "create, then apply each event"
Repo -> Agg: "handle(command)"
Agg -> Repo: "new events" {style.stroke-dash: 3}
Repo -> Store: "store events, expecting position 7"
Repo -> App: "Ok(())" {style.stroke-dash: 3}
```

If snapshots are enabled, the repository loads the latest snapshot, and then only the events after it.

Each event is stored in an `event::Envelope`, which contains its ID, position and metadata, and the kind and ID of its aggregate. Aggregates only receive the event itself. Projections and reactors also receive an `EventContext`.

## Loading a Projection

`Projection::filters` defines both which events to load and which handler to call for each one. The repository loads all matching events with a single query, and applies them in order.

## Running Subscriptions and Reactors

Subscriptions and reactors share the same implementation. They read existing events first, and then wait for new ones:

```d2
direction: right

Start -> Existing events: "from the last checkpoint"
Existing events -> New events: "caught up"
New events -> New events: "on notification, or every 250 ms"
```

After a crash, an event can be delivered again, but events are never skipped.

## Positions and Checkpoints

An event store has two associated types that identify a point in its history:

| | `Position` | `Checkpoint` |
|---|---|---|
| Orders | The events of one aggregate | All events, in the order they are delivered |
| Used for | Optimistic concurrency and aggregate snapshots | Subscriptions, reactors and projection snapshots |
| Visible as | The versions in a conflict error | A consistency token |

They are separate because the order in which positions are assigned can be different from the order in which events become visible. The next section has an example.

A consistency token can refer to an event that a subscription doesn't include. Stores therefore also send `Delivery::Frontier` when they have passed events that don't match the subscription's filters. Without this, waiting for such a token would never finish.

## Event Ordering in PostgreSQL

PostgreSQL assigns an event's position when the event is inserted, but other connections can't see the event until its transaction commits. An event with a higher position can therefore become visible first:

```d2
shape: sequence_diagram

A: Transaction A
DB: PostgreSQL
B: Transaction B
Sub: Subscription

A -> DB: "insert event 5"
B -> DB: "insert event 6, commit"
Sub -> DB: "read new events"
DB -> Sub: "event 6 is visible, but A is still open" {style.stroke-dash: 3}
A -> DB: "commit"
Sub -> DB: "read new events"
DB -> Sub: "events 5 and 6" {style.stroke-dash: 3}
```

If the subscription processed event 6 and saved that as its checkpoint, it would never read event 5. To prevent this, it checks which transactions are writing to `es_events`, and waits for them to finish. Transactions started by Sourcery normally take a few milliseconds.

This is the reason for the [restrictions in production](../essentials/postgresql.md#production-considerations). A read replica can't see which transactions are open on the primary server, and a long transaction delays all subscriptions. The comments in [`boundary.rs`](https://github.com/danieleades/sourcery/blob/main/sourcery-postgres/src/boundary.rs) describe the algorithm in detail.
