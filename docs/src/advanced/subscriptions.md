# Subscriptions

While `load_projection` rebuilds a projection from scratch on each call, **subscriptions** maintain an in-memory projection that updates in real time as events are committed.

## Basic Usage

Use `Repository::subscribe` to create a `subscription::Builder`, call `start()`, then read the current state and stream subsequent updates via `updates()`:

```rust,ignore
use tokio_stream::StreamExt;

let subscription = repository
    .subscribe::<Dashboard>(())
    .start()
    .await?;

// Current state plus a stream of every subsequent update, captured atomically
// so no update is missed across the boundary.
let (dashboard, mut updates) = subscription.updates();
println!("{dashboard:?}");
while let Some(dashboard) = updates.next().await {
    println!("{dashboard:?}");
}
```

The instance ID argument matches the projection's `InstanceId` type. For singleton projections (`InstanceId = ()`), pass `()`.
`start()` returns once every event committed before the call has been applied, so `current()` never returns a state from before then. To limit how long that may take, put a timeout around `start()`.
The projection must be `Clone`. It needs `Serialize` and `DeserializeOwned` only if you call `with_snapshots`.

## How Subscriptions Work

A subscription:

1. **Catch-up phase** — Replays all historical events matching the projection's filters
2. **Live phase** — Transitions to processing events as they are committed
3. **Publish updates** — Makes the new state available to `current()` and any `updates()` stream

```d2
shape: sequence_diagram

App: Application
Sub: Subscription
Store: "event::Store"

App -> Sub: "subscribe::<P>(instance_id)"
Sub -> Store: "subscribe(filters, from_checkpoint)"
Store -> Sub: "Historical events" {style.stroke-dash: 3}
Sub -> Sub: "Replay events (catch-up)"
Sub -> App: "start() returns (caught up)" {style.stroke-dash: 3}
Store -> Sub: "Live event" {style.stroke-dash: 3}
Sub -> Sub: "apply_projection()"
Sub -> App: "updates() stream -> projection" {style.stroke-dash: 3}
```

## Consuming Updates

`updates()` returns the current state together with a stream that yields the latest state whenever it changes. Events applied before the call, including the whole catch-up phase, are already in the returned state. Use it to keep something in step with the read model, such as a dashboard or a cache:

```rust,ignore
let (initial, mut updates) = subscription.updates();
render(&initial);
while let Some(projection) = updates.next().await {
    broadcast_to_clients(&projection);
}
```

The stream yields states, not events. If several events arrive before the consumer polls again, it sees only the newest state, so a slow consumer never delays the subscription. To act on every event, use a [reactor](reactors.md) instead. The stream ends when the subscription stops or fails.

For a one-off read, such as a guard check, call `current()` instead. It composes with `wait_for` (see [Read-Your-Writes](#read-your-writes-consistency)):

```rust,ignore
let dashboard = subscription.current();
```

## Stopping a Subscription

The `start()` method returns a `subscription::Running` handle. Call `stop()` for graceful shutdown:

```rust,ignore
subscription.stop().await?;
```

The subscription finishes the event it's working on, saves a snapshot if the policy says one is due, then terminates. Dropping the subscription sends a best-effort stop signal, but use `stop()` when you need deterministic shutdown and error handling.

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

It covers the events that were committed before the reactor started. For later ones, use a [token](#read-your-writes-consistency). Giving up on waiting leaves the reactor running, and you can call `caught_up()` again. If the reactor fails first, it returns `subscription::WaitError::Stopped`, and `stop()` returns the reason.

Keep the handle for as long as the reactor should run, because dropping it stops the reactor.

Each failed reaction is logged as a warning, with the reactor's `kind`, the event's ID and the number of attempts so far. That is how to notice a reactor that keeps retrying: it's still running, so `stopped()` doesn't return.

## Noticing a Failure

A subscription or reactor runs until you stop it, unless something goes wrong, such as an event that can't be decoded. Your application carries on without it: a read model stops updating, or emails stop being sent.

`stopped()` waits for that to happen. Use it in `select!` with whatever else your application is waiting for, then call `stop()`:

```rust,ignore
{{#include ../../../examples/reactor_failure.rs:stopped}}
```

This handles both ways of getting there. If the server finished, `stop()` shuts the reactor down cleanly. If the reactor failed, `stop()` returns the reason.

Run the whole example with `cargo run --example reactor_failure`.

## Subscription Snapshots

By default, subscriptions don't persist snapshots. Use `with_snapshots` to provide a snapshot store for faster restart:

```rust,ignore
let snapshot_store = snapshot::inmemory::Store::new();

let subscription = repository
    .subscribe::<Dashboard>(())
    .with_snapshots(snapshot_store, snapshot::Policy::Every(100))
    .start()
    .await?;

let (dashboard, mut updates) = subscription.updates();
println!("{dashboard:?}");
while let Some(dashboard) = updates.next().await {
    println!("{dashboard:?}");
}
```

The subscription loads the most recent snapshot on startup and saves new ones as events are processed, following the policy. The snapshot's stored checkpoint becomes the resume point. For PostgreSQL, use `snapshot::postgres::Store` to persist the cursor and projection state across restarts.

## Read-Your-Writes Consistency

Subscription-fed read models are **eventually consistent**: after a command commits, the background subscription needs a moment to observe and apply the new event, so a read immediately after a write may not yet reflect it. Consistency tokens bridge that gap into an on-demand **read-your-writes** guarantee.

The one-shot path is to call `tracked()` on a `create`, `update` or `upsert`. Executing it performs the write and hands back a token naming *exactly* that commit. Pass it to `read_after`, which awaits the token when present and returns the live read model.

```rust,ignore
// 1. Write and get back an exact token for this commit.
let token = repository.update::<Account>(&id, &metadata).tracked().execute(&deposit).await?;

// 2. Await the token, then read the live read model.
let dashboard = subscription.read_after(token).await?;
```

`read_after` is convenience sugar for `wait_for(token).await?` followed by `current()`. `current()` is a non-blocking read of the live projection that does **not** consume the update stream, so the lower-level pair is still useful when you need only a progress barrier, want to await several tokens before one read, or want multiple reads after a single wait.

The token is `None` only when the command produced no events (nothing to wait for). Because the token is bound to your commit — not the global head — awaiting it never blocks on unrelated concurrent writes. `wait_for` is event-driven — it wakes when the runtime advances, without polling — and carries no timeout, so wrap it in `tokio::time::timeout` or `select!` to bound the wait. It returns `subscription::WaitError::Stopped` if the runtime stops before reaching the token, rather than hanging.

For a non-blocking snapshot of progress, use `processed()`, which returns the latest checkpoint the subscription has applied (or `None`).

### Minting a token without a write: `consistency_token`

When there is no single write to hang a token on, `repository.consistency_token()` mints one from the log's current global head:

- **Read-freshness / monotonic reads** — capture "as current as *now*" without writing, then await it before a read so the read never regresses.
- **Batching writes** — perform many cheap `update`s, then mint *one* token covering all of them instead of collecting and `max()`-ing per-write tokens.
- **Out-of-band writes** — the write happened through a path that didn't return a token (another service, a migration, a raw retry loop).

`consistency_token()` returns `None` only when the store is empty. Since it captures the global head, awaiting it may block on unrelated concurrent writes — prefer `tracked()` for the plain "wait for the write I just made" case.

### Why filtered-out writes still resolve

A `ConsistencyToken` is **global** — a point in the commit order, independent of which events a given projection consumes. So a token can name a write the subscription filters out entirely. The subscription still resolves it: alongside matching events, the store delivers `Delivery::Frontier` markers that advance a global progress cursor across filtered-out commits. Without frontiers, `wait_for` would stall forever on such a token because the projection's own cursor would never reach it.

### Across process boundaries

`ConsistencyToken` is `Serialize`/`DeserializeOwned`. Return it to a client from the write response, then have the client present it on a subsequent read request; the read side awaits it before querying. This extends the read-your-writes guarantee across a network boundary. To combine several writes, keep the largest token (`tokens.into_iter().max()`).

### You usually don't need this for your own entity

`load_projection` rebuilds from the event stream on each call and is already strongly consistent with prior writes — it never observes the eventual-consistency window. Tokens exist specifically for *subscription-fed* read models. For "is **my entity** updated?", the on-demand `load_projection` path is simpler and immune to global-checkpoint latency.

## The `subscription::Store` Trait

Not all stores support push notifications. The `subscription::Store` trait extends `event::Store` with a `subscribe` method that returns a stream of `Delivery` items:

```rust,ignore
{{#include ../../../sourcery-core/src/subscription.rs:subscription_store_trait}}
```

The cursor is `event::Store::Checkpoint`, not an `event::Store::Position`. `Position` is the per-stream version used for optimistic concurrency; `Checkpoint` orders events for *delivery* and is gap-free for resumption. Delivery is at-least-once and strictly increasing in checkpoint — the subscription loop deduplicates by checkpoint, so handlers must be idempotent.

Each stream item is a `Delivery`:

- `Delivery::Event` — a filter-matching event at its delivery checkpoint.
- `Delivery::Frontier` — no event, just a stable global checkpoint through which the store guarantees no further matching event will arrive. Frontiers let a subscription advance a *global* progress cursor across events it filters out; this is what makes [read-your-writes](#read-your-writes-consistency) resolve for writes that don't touch the projection. Stores that can't cheaply compute a frontier may omit it.

`latest_checkpoint` returns the newest committed checkpoint across *all* events, ignoring filters; it backs [`consistency_token`](#minting-a-token-without-a-write-consistency_token). Every commit also returns the checkpoint of its last event, which is how `tracked()` mints a token bound to a single write rather than the global head.

Both built-in stores implement the trait:

- The in-memory store uses `tokio::sync::broadcast`, with the global position as its checkpoint.
- The PostgreSQL store uses `LISTEN/NOTIFY` for low-latency wake-ups plus a polling fallback, and a transaction-id high-water-mark for its checkpoint, so events are never skipped when positions become visible out of order under concurrent commits.
- PostgreSQL subscriptions survive outages. If the database is busy or unreachable, they log a warning, keep retrying, and carry on from where they were. Subscriptions sharing a store also share one listener connection, opened in addition to your pool.

## When to Use Subscriptions

| Use Case | Approach |
|----------|----------|
| One-off query | `load_projection` |
| Real-time dashboard | `subscribe` |
| Pre-computed read model | `subscribe` with snapshots |
| Guard condition from live state | `subscribe` + `current()` |
| Read-your-writes on a live read model | `subscribe` + `tracked` / `read_after` |
| Batch reporting | `load_projection` |

## Example

See [`examples/read_your_writes.rs`](https://github.com/danieleades/sourcery/blob/main/examples/read_your_writes.rs) for a focused read-your-writes example, and [`examples/subscription_billing.rs`](https://github.com/danieleades/sourcery/blob/main/examples/subscription_billing.rs) for a complete working subscription scenario demonstrating:

- Live subscription read via `current()` / `read_after`
- Multi-aggregate projection (Subscription + Invoice)
- Guard conditions from live state
- Read-your-writes before querying the live model
- Graceful shutdown

## Next

[Reactors](reactors.md) — Acting on events, and coordinating aggregates
