# CQRS Overview

**Command Query Responsibility Segregation** (CQRS) separates the write model (how you change data) from the read model (how you query data). Event sourcing and CQRS complement each other naturally.

## The Split

```d2
Write: "Write Side (Commands)" {
  Command -> Aggregate -> Events -> Store: Event Store {
    shape: cylinder
  }
}

Read: "Read Side (Queries)" {
  Store: Event Store {
    shape: cylinder
  }
  Store -> Projection -> View: Read Model {
    shape: cylinder
  }
  View -> Query
}

Write.Store -> Read.Store: {style.stroke-dash: 3}
```

**Write side**: Commands validate against the aggregate and produce events. The aggregate enforces business rules.

**Read side**: Projections consume events and build optimised views for queries. Each projection can structure data however the UI needs.

## Why Separate?

| Concern | Write Model | Read Model |
|---------|-------------|------------|
| **Optimised for** | Consistency, validation | Query performance |
| **Structure** | Reflects domain behaviour | Reflects UI needs |
| **Updates** | Transactional | Eventually consistent |
| **Scaling** | Consistent writes | Replicated reads |

A single aggregate might feed multiple projections (account summary, transaction history, fraud detection, analytics). Each projection sees the same events but builds a different view.

## In This Crate

The crate models CQRS through:

- **`Aggregate`** + **`HandleCreate<C>` / `Handle<C>`** — the write side
- **`Projection`** + **`ApplyProjection<E>`** — the read side
- **`Repository`** — orchestrates both

```rust,ignore
// Write: create stream
repository
    .create::<Account>(&id, &metadata)
    .execute(&open)
    .await?;

// Write: execute command on existing stream
repository
    .update::<Account>(&id, &metadata)
    .execute(&command)
    .await?;

// Read: load a projection
let summary = repository
    .load_projection::<AccountSummary>(&())
    .await?;
```

## Eventual Consistency

With CQRS, read models may not immediately reflect the latest write. In this crate, that applies to read models kept by a [subscription](../advanced/subscriptions.md). This is fine for most UIs—users expect slight delays. When it isn't, [wait for the write](../advanced/subscriptions.md#read-your-writes-consistency), or use `load` or `load_projection`, which always include every event saved so far.

## Next

[Architecture](architecture.md) — How the components fit together
