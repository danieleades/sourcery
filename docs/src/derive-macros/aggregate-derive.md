# The Aggregate Derive

`#[derive(Aggregate)]` removes aggregate boilerplate by generating the event enum and aggregate wiring.

## Basic Usage

```rust,ignore
use sourcery::Aggregate;

#[derive(Debug, Aggregate)]
#[aggregate(
    id = String,
    create(AccountOpened),
    events(FundsDeposited, FundsWithdrawn)
)]
pub struct Account {
    balance: i64,
}
```

Then add:

- `Create<E>` impls for the events in `create(...)`, which start a stream
- `Apply<E>` impls for the events in `events(...)`, which change the aggregate after that
- `HandleCreate<C>` impls for create commands
- `Handle<C>` impls for commands on existing streams

## Attribute Reference

| Attribute | Required | Description |
|-----------|----------|-------------|
| `id = Type` | Yes | Aggregate identifier type |
| `create(E1, E2, ...)` | No | Events that can start a stream, handled by `Create<E>`. Generates `{Name}CreationEvent` (default: any event, using `Default` plus `Apply`) |
| `events(E1, E2, ...)` | Unless `create(...)` has all of them | Events that change the aggregate, handled by `Apply<E>` |
| `kind = "name"` | No | Aggregate type identifier (default: kebab-case struct name) |
| `event_enum = "Name"` | No | Generated enum name (default: `{Struct}Event`) |
| `derives(T1, T2, ...)` | No | Additional derives for generated event enum (always includes `Clone`) |

Between them, `create(...)` and `events(...)` must list every event type that its streams contain, including [ones no longer produced](../advanced/event-versioning.md#removing-an-event).

Each event goes in one list, so it has one handler. If a creation event comes later in a stream, such as when a closed account is opened again, it creates the aggregate afresh and the previous state is lost.

## Aggregates Without a Creation Event

Some aggregates have no special first event. A customer's points balance, for example, exists from the first time they earn any. Leave out `create(...)`, and the aggregate starts from `Default` and applies whichever event comes first:

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(id = String, events(PointsEarned, PointsRedeemed))]
pub struct LoyaltyAccount { points: u64 }
```

## Typical Customisation

### Customising the Kind

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(
    kind = "bank-account",
    id = String,
    events(FundsDeposited)
)]
pub struct Account { /* ... */ }
```

### Customising Event Enum Name

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(
    event_enum = "BankEvent",
    id = String,
    events(FundsDeposited)
)]
pub struct Account { /* ... */ }
```

### Adding Derives to Event Enum

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(
    id = String,
    events(FundsDeposited),
    derives(Debug, PartialEq)
)]
pub struct Account { /* ... */ }
```

## What Gets Generated (Reference)

Given:

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(id = String, events(FundsDeposited, FundsWithdrawn))]
pub struct Account { balance: i64 }
```

The macro generates:

- `enum AccountEvent { ... }`
- `impl Aggregate for Account`
- `impl From<E> for AccountEvent` per event
- `impl event::Kind for AccountEvent`
- `impl serde::Serialize for AccountEvent`
- `impl event::Decode for AccountEvent`

### Event Enum

```rust,ignore
#[derive(Clone)]
pub enum AccountEvent {
    FundsDeposited(FundsDeposited),
    FundsWithdrawn(FundsWithdrawn),
}
```

### `From` Implementations

```rust,ignore
impl From<FundsDeposited> for AccountEvent {
    fn from(event: FundsDeposited) -> Self {
        AccountEvent::FundsDeposited(event)
    }
}
```

### Aggregate Implementation

```rust,ignore
impl Aggregate for Account {
    const KIND: &'static str = "account";
    type Event = AccountEvent;
    type Id = String;
    type CreationEvent = AccountEvent;

    fn from_first_event(event: &Self::CreationEvent) -> Self {
        let mut this = Self::default();
        this.apply_event(event);
        this
    }

    fn apply_event(&mut self, event: &Self::Event) {
        match event {
            AccountEvent::FundsDeposited(e) => Apply::apply(self, e),
            AccountEvent::FundsWithdrawn(e) => Apply::apply(self, e),
        }
    }
}
```

### `event::Decode` Implementation

The generated enum supports replay/deserialisation from stored events by kind.

## Requirements

- Aggregate struct must implement `Default`, unless you use `create(...)`.
- Event types must implement `DomainEvent`.
- `Serialize + DeserializeOwned` on aggregate state is only required when using snapshots.

## Next

[Manual Implementation](manual-implementation.md) — Implementing without the macro
