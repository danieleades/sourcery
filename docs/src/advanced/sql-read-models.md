# SQL Read Models

Projections are held in memory. If you need pagination, searching or joins, store the read model in database tables instead, and use a [reactor](../essentials/reactors.md) to keep them up to date.

[Reactors can receive an event more than once](../essentials/reactors.md#idempotency), so the update must be idempotent. This example uses two tables: `accounts` has the data, and `accounts_handled` records which events have been processed.

```rust,ignore
{{#include ../../../examples/guide/src/sql_read_models.rs:tables}}
```

The reactor updates both tables in one transaction. If the event is already in `accounts_handled`, it makes no changes:

```rust,ignore
{{#include ../../../examples/guide/src/sql_read_models.rs:reactor}}
```

The implementations for `AccountOpened` and `FundsWithdrawn` are similar. To use event IDs in queries, enable the `uuid` feature of `sqlx`.

Start it in the same way as other reactors. Because repeated events have no effect, you can save checkpoints less often to reduce the load on the database:

```rust,ignore
{{#include ../../../examples/guide/src/sql_read_models.rs:start}}
```

If each event only inserts a row, you don't need the second table. Use the event ID as the primary key, and insert with `ON CONFLICT DO NOTHING`.

## Wait for a Write

Like subscriptions, the table is updated shortly after an event is stored. To make sure that a query includes a write, get a [consistency token](read-your-writes.md) and wait for the reactor before you run the query:

```rust,ignore
{{#include ../../../examples/guide/src/sql_read_models.rs:wait}}
```

## Change the Table

To change the structure of the read model, build a new one alongside it:

1. Create a new table, and a new reactor with a different `kind`. The reactor starts from the first event.
2. Wait until the reactor has [processed the existing events](../essentials/reactors.md#wait-for-existing-events).
3. Change your queries to use the new table.
4. Remove the old reactor and table.
