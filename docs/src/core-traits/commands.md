# Commands

Commands request a state change. They can be rejected.

## Basic Usage

1. Define a command struct
2. Implement `HandleCreate<C>` for create commands (new streams)
3. Implement `Handle<C>` for existing aggregate commands
4. Return events or a domain error

```rust,ignore
#[derive(Debug)]
pub struct Deposit {
    pub amount: i64,
}

impl Handle<Deposit> for Account {
    type Error = NonPositiveDeposit;

    fn handle(&self, cmd: &Deposit) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        if cmd.amount <= 0 {
            return Err(NonPositiveDeposit);
        }
        Ok(vec![FundsDeposited { amount: cmd.amount }.into()])
    }
}
```

## Executing Commands

```rust,ignore
// First command for a new stream
repository
    .create::<Account>(&account_id, &metadata)
    .execute(&OpenAccount { initial_balance: 0 })
    .await?;

// Subsequent commands for an existing stream
repository
    .update::<Account>(&account_id, &metadata)
    .execute(&Deposit { amount: 100 })
    .await?;
```

## Validation Patterns

- Reject invalid input (`Result::Err`)
- Emit one or more events when valid
- Return `vec![]` for valid no-op commands

```rust,ignore
if cmd.amount == 0 {
    return Ok(vec![]);
}
```

## Calling a Service

Handlers can't call a service, such as one that looks up a price. They are synchronous on purpose: the result depends only on the aggregate and the command, so a handler is easy to test, and safe to run again after a conflict.

Call the service first, and put what you learn in the command:

```rust,ignore
{{#include ../../../examples/coordination.rs:command}}
```

This is for fetching information. To *do* something, such as charging a card or sending an email, save the event first and act on it in a [reactor](../advanced/reactors.md). Otherwise the command could still be rejected after the card has been charged.

## Changing Two Aggregates

A command changes one aggregate. To change another as a result, [use a reactor](../advanced/reactors.md#coordinating-two-aggregates).

## Trait Reference

### The `Handle<C>` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/aggregate.rs:handle_trait}}
```

Key points:

- Takes `&self` (validate against current state)
- `Error` lists only what can go wrong with this command, and is what callers of `update` get
- Returns the events to save, if any, as `UpdateEvent`s: those that can come later in a stream
- Returns `Result` (commands can fail)

### The `HandleCreate<C>` Trait

```rust,ignore
{{#include ../../../sourcery-core/src/aggregate.rs:handle_create_trait}}
```

A creation command returns `Created`, which holds the events of the new stream. The first must be one of the aggregate's creation events, listed in `create(...)`, or the code doesn't compile:

```rust,ignore
Ok(Created::new(AccountOpened { initial_balance: 0 }))

// Save more events along with it
Ok(Created::new(AccountOpened { initial_balance: 0 }).and(FundsDeposited { amount: 100 }))

// Or as many as there are
let mut created = Created::new(AccountOpened { initial_balance: 0 });
created.extend(command.deposits.iter().map(|&amount| FundsDeposited { amount }));
Ok(created)
```

To create nothing, return an error.

## Command Naming

Commands are imperative:

| Good | Bad |
|------|-----|
| `Deposit` | `FundsDeposited` |
| `PlaceOrder` | `OrderPlaced` |
| `RegisterUser` | `UserRegistered` |
| `ChangePassword` | `PasswordChanged` |

## Next

[Projections](projections.md) — Building read models from events
