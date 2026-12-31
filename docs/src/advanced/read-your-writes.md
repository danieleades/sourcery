# Read-Your-Writes Consistency

A [subscription](../essentials/subscriptions.md) processes each event shortly after it's stored. This usually takes a few milliseconds, but if you read from the subscription in that time, the result doesn't include the event yet.

For example, a customer deposits 50 and is then shown their balance:

```d2
shape: sequence_diagram

App: Your application
Store: Event store
Sub: Subscription

App -> Store: "deposit 50"
Store -> App: "stored" {style.stroke-dash: 3}
App -> Sub: "what is the balance?"
Sub -> App: "100, without the deposit" {style.stroke-dash: 3}
Store -> Sub: "FundsDeposited"
Sub -> Sub: "balance is now 150"
```

The deposit was stored, but the customer sees their old balance and may think that it failed. *Read-your-writes consistency* means that a read always includes the changes that the same user has just made.

This only affects read models that are updated in the background. `load` and `load_projection` read directly from the event store, so they always include the latest events.

## Wait for a Write

To make sure that a read includes a particular write:

1. Call `tracked()` before you execute the command. `execute` then returns a *consistency token*, which identifies the position of the new events in the event store.
2. Pass the token to `read_after()`. It waits until the subscription has processed all events up to that position, and then returns the projection.

```rust,ignore
{{#include ../../../examples/guide/src/read_your_writes.rs:read_after}}
```

The token is an `Option`, because a command can succeed without producing any events. If it's `None`, `read_after` returns immediately.

## Read in a Separate Request

In a web application, the write and the read are often two separate requests. Include the token in the response to the first one, and have the client send it with the second. Tokens can be serialised with serde.

```rust,ignore
{{#include ../../../examples/guide/src/read_your_writes.rs:requests}}
```

The two requests can be handled by different instances of your application, because the token refers to a position in the shared event store.

This example also sets a timeout, because `read_after` otherwise waits for as long as it takes. If the time runs out, you can return an error, or call `current()` to return the projection as it is. If the subscription stops while you're waiting, `read_after` returns `WaitError::Stopped`.

## Other Ways to Wait

| To wait for | Use |
|---|---|
| Several writes | The largest token: `tokens.into_iter().max()` |
| All events stored so far | A token from `consistency_token()`, as shown below |
| A subscription, without reading it | `wait_for(token)` |
| A [reactor](../essentials/reactors.md) to process an event | `wait_for(token)`, which reactors also have |

`consistency_token()` is useful after an import, or if you don't have a token for each write:

```rust,ignore
{{#include ../../../examples/guide/src/read_your_writes.rs:everything}}
```
