# Test Framework

The crate provides two testing utilities:

- **`test::Framework`**: Unit testing aggregates in isolation (no stores, no serialization)
- **`RepositoryExt`**: Integration testing with real repositories (seeding data, simulating concurrency)

## Enabling the Test Framework

Add the `test-util` feature to your dev dependencies:

```shell
cargo add --dev sourcery --features test-util
```

## Basic Usage

```rust,ignore
use sourcery::{Created, test};

#[test]
fn deposit_increases_balance() {
    test::Framework::<Account>::given(Created::new(FundsDeposited { amount: 100 }))
        .when(&Deposit { amount: 50 })
        .then_expect_events(&[FundsDeposited { amount: 50 }.into()]);
}
```

## Given Methods

Set up initial state with `given(events)`:

```rust,ignore
// With existing events
test::Framework::<Account>::given(
    Created::new(AccountOpened { initial_balance: 0 })
        .and(FundsDeposited { amount: 100 })
        .and(FundsWithdrawn { amount: 30 }),
)  // Balance is now 70

// No stream yet
test::Framework::<Account>::new()
```

## When Methods

### `when_create(command)`

Execute a creation command against a stream that does not yet exist:

```rust,ignore
test::Framework::<Account>::new()
    .when_create(&OpenAccount { initial_balance: 100 })
```

### `when(command)`

Execute an update command against an existing aggregate:

```rust,ignore
.when(&Withdraw { amount: 50 })
```

## Then Methods

Assert outcomes with these methods:

```rust,ignore
// Expect specific events (requires PartialEq on events)
.then_expect_events(&[FundsWithdrawn { amount: 50 }.into()])

// Expect no events (valid no-op)
.then_expect_no_events()

// Expect any error
.then_expect_error()

// Expect specific error
.then_expect_error_eq(&AccountError::InsufficientFunds)
```

Additional methods: `then_expect_error_message(substring)` for substring matching, `into_result()` to get the raw `Result` for custom assertions.

## Complete Test Suite Example

```rust,ignore
use sourcery::test;

#[test]
fn opens_account() {
    test::Framework::<Account>::new()
        .when_create(&OpenAccount { initial_balance: 100 })
        .then_expect_events(&[AccountOpened { initial_balance: 100 }.into()]);
}

#[test]
fn rejects_overdraft() {
    test::Framework::<Account>::given(Created::new(AccountOpened { initial_balance: 100 }))
        .when(&Withdraw { amount: 150 })
        .then_expect_error_eq(&AccountError::InsufficientFunds);
}

#[test]
fn rejects_invalid_opening_balance() {
    test::Framework::<Account>::new()
        .when_create(&OpenAccount { initial_balance: 0 })
        .then_expect_error();
}
```

## Testing Projections

Projections don't use `test::Framework`. Test them directly by calling `init()` and `apply_projection()`:

```rust,ignore
use sourcery::{ApplyProjection, DomainEvent, EventContext, Projection, event::Uuid};

#[test]
fn projection_aggregates_deposits() {
    let mut proj = AccountSummary::init(&());

    for (id, amount) in [("ACC-001", 100), ("ACC-002", 50), ("ACC-001", 25)] {
        let id = id.to_string();
        let ctx = EventContext::new(Uuid::nil(), "account", &id, FundsDeposited::KIND, &());
        proj.apply_projection(ctx, &FundsDeposited { amount });
    }

    assert_eq!(proj.accounts.get("ACC-001"), Some(&125));
    assert_eq!(proj.accounts.get("ACC-002"), Some(&50));
}
```

## Next

[Design Decisions](../reference/design-decisions.md) — Why the crate works this way
