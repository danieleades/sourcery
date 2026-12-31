# Introduction

**Sourcery** is a Rust library for building event-sourced applications. Instead of storing the current state of your data, you store the events that led to it, and derive the state from those.

The library has four main concepts:

- **Aggregates** handle commands. They check your business rules and produce events.
- **Events** are stored permanently, in order.
- **Projections** build read models from events, for queries.
- **Reactors** perform side effects in response to events, such as sending an email.

```d2
direction: right

Command -> Aggregate -> Events
Events: {shape: cylinder}
Events -> Projection
Events -> Reactor
```

This is what it looks like to execute a command and load a projection:

```rust,ignore
bank.update::<Account>(&id, &request)
    .execute(&Withdraw { amount: 30 })
    .await?;

let total = bank.load_projection::<TotalBalance>(&()).await?;
```

The [Quick Start](getting-started/quick-start.md) has the complete example.

## When to Use It

Event sourcing is a good fit for applications that need an audit history, have complex business rules, or need several different views of the same data. For a simple CRUD application, it adds more complexity than it's worth.

| Included | Not included |
|----------|--------------|
| PostgreSQL and in-memory event stores | Stores for other databases |
| Optimistic concurrency control | Command bus |
| Read models, loaded on demand or updated continuously | Message broker integrations |
| Reactors that resume after a restart | Scheduler |

See [Comparison with Other Libraries](reference/comparison.md) for the alternatives.

## Using This Guide

**Getting Started** and **Essentials** cover what most applications need. The **Advanced** pages are independent of each other, so you can read them as you need them. **Reference** covers the internals, custom stores and design decisions.
