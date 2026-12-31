# Custom Filters

The derives select events by type, and optionally by aggregate. To select them in other ways, implement `Projection` or `Reactor` yourself and define the filters.

## Projections

This projection compares two accounts:

```rust,ignore
{{#include ../../../examples/guide/src/custom_filters.rs:projection}}
```

`InstanceId` is the type of the argument that you pass when you load the projection:

```rust,ignore
{{#include ../../../examples/guide/src/custom_filters.rs:load}}
```

`init` creates the projection before any events are applied. You can use it to set initial values, or to store part of the instance ID as in this example.

## Reactors

This reactor only handles events from one account:

```rust,ignore
{{#include ../../../examples/guide/src/custom_filters.rs:reactor}}
```

`filters` receives the instance ID rather than `&self`. A reactor's [checkpoint](../essentials/reactors.md#checkpoints) is stored under its instance ID, so this ensures that the checkpoint always matches the filters.

To handle events from many accounts, it's usually better to run one reactor for all accounts and check `ctx.aggregate_id`.

## Available Filters

| Method | Selects |
|--------|---------|
| `event::<E>()` | All events of type `E` |
| `event_for::<A, E>(&id)` | Events of type `E` from one aggregate |
| `events::<AccountEvent>()` | All events in an enum, from any aggregate |
| `events_for::<A>(&id)` | All events from one aggregate. Fails if there is an [event that isn't listed](event-versioning.md#remove-an-event) |

If several filters for the same type match an event, the event is only applied once. If you register both an event type and an enum that contains it, both handlers are called.

## Filter by Metadata

The event store can't filter by metadata. Check it in the handler instead:

```rust,ignore
if ctx.metadata.tenant_id == self.tenant_id {
    self.orders += 1;
}
```
