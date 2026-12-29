# Domain Events

Events are facts: things that already happened.

## Basic Usage

Define a plain struct and derive `DomainEvent` with a stable `kind`.

```rust,ignore
#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "order.placed")]
pub struct OrderPlaced {
    pub product_id: String,
    pub quantity: u32,
    pub unit_price: i64,
}
```

## Rules of Thumb

- Use past tense names (`OrderPlaced`, not `PlaceOrder`)
- Keep `kind` stable forever once persisted. It has no default, so renaming the struct can't change it
- Keep payload focused on a single fact

## Why First-Class Structs?

This crate keeps events as standalone structs rather than forcing enum variants:

- Reuse across aggregates
- Decoupled projections by event type
- Smaller, explicit imports

The aggregate derive still generates an internal event enum for replay and storage routing.

If your events are already in one enum, you can [use it as it is](../derive-macros/manual-implementation.md#using-an-existing-event-enum).

## Naming the `kind`

```rust,ignore
#[event(kind = "order.placed")] // Good
#[event(kind = "OrderPlaced")]  // Acceptable
#[event(kind = "placed")]       // Too generic
```

## Event Design Guidelines

1. Include values needed to replay decisions later.
2. Keep aggregate IDs in the envelope, not event payload.
3. Prefer multiple specific events over one broad event.

## Trait Reference

```rust,ignore
pub trait DomainEvent {
    const KIND: &'static str;
}
```

## Next

[Commands](commands.md) — Handling requests that produce events
