# What Is Event Sourcing?

Most applications store the current state of their data, and overwrite it when something changes. With event sourcing, you store each change as an event, and calculate the current state from the events:

```d2
direction: right

Storing state: {
  a: "balance = 100"
  b: "balance = 150"
  c: "balance = 50"
  a -> b: "update"
  b -> c: "update"
}

Event sourcing: {
  a: "Deposited 100"
  b: "Deposited 50"
  c: "Withdrew 100"
  a -> b -> c
  c -> d: "apply all"
  d: "balance = 50" {style.stroke-dash: 3}
}
```

The balance is the same in both cases, but the events also record how it was reached.

Events are never modified or deleted once they are stored. To correct a mistake, you store another event that reverses it.

## Commands and Queries

Sourcery uses separate models for writing and reading data. This is known as CQRS (Command Query Responsibility Segregation).

| | Aggregate (write model) | Projection (read model) |
|---|---|---|
| Purpose | Checks business rules and produces events | Provides data for queries |
| Built from | Its own events | Events from any number of aggregates |

Projections can be added at any time. A new projection is built from all existing events, including those stored before it was written.

## Trade-offs

- There are more concepts and more code than in a CRUD application.
- Your code must be able to read old events for as long as they are stored. See [Event Versioning](../advanced/event-versioning.md).
- Read models that are updated in the background are eventually consistent, so they can be slightly out of date. See [Read-Your-Writes Consistency](../advanced/read-your-writes.md).
