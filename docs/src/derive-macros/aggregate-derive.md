# The Aggregate Derive

`#[derive(Aggregate)]` removes aggregate boilerplate by generating the event enum and aggregate wiring.

## Basic Usage

```rust,ignore
use sourcery::Aggregate;

#[derive(Debug, Aggregate)]
#[aggregate(
    kind = "account",
    id = String,
    create(AccountOpened),
    events(FundsDeposited, FundsWithdrawn)
)]
pub struct Account {
    balance: i64,
}
```

Then add:

- `Create<E>` impls for the events in `create(...)`, which can come first in a stream
- `Apply<E>` impls for the events in `events(...)`, which can come later
- `HandleCreate<C>` impls for create commands
- `Handle<C>` impls for commands on existing streams

## Attribute Reference

| Attribute | Required | Description |
|-----------|----------|-------------|
| `kind = "name"` | Yes | The name that its streams are saved under |
| `id = Type` | Yes | Aggregate identifier type |
| `create(E1, E2, ...)` | No | Events that can come first, handled by `Create<E>` (default: any event, using `Default` plus `Apply`) |
| `events(E1, E2, ...)` | Unless nothing can follow `create(...)` | Events that can come later, handled by `Apply<E>` |
| `event_enum = "Name"` | No | Generated enum name (default: `{Struct}Event`) |
| `derives(T1, T2, ...)` | No | Additional derives for generated event enum (always includes `Clone`) |

Never change an aggregate's `kind`: under a new name, its existing streams can't be found. That is why it doesn't default to the struct's name, which you can rename freely.

Between them, `create(...)` and `events(...)` must list every event type that its streams contain, including [ones no longer produced](../advanced/event-versioning.md#removing-an-event).

## Which List to Use

| The event can come | List it in | Implement |
|---|---|---|
| First only, like `AccountOpened` | `create(...)` | `Create` |
| Later only, like `FundsWithdrawn` | `events(...)` | `Apply` |
| Either first or later | Both | `Create` and `Apply` |

The compiler checks this. `handle` can't return `AccountOpened`, because an account can't be opened twice, and `handle_create` can't start a stream with `FundsWithdrawn`. If a stream already has an event in the wrong place, loading it is an error.

If *any* event can come first, you don't need to distinguish them. Leave out `create(...)`, and the aggregate starts from `Default` and applies whichever comes first:

```rust,ignore
#[derive(Default, Aggregate)]
#[aggregate(kind = "visitor-activity", id = String, events(PageViewed, LinkClicked))]
pub struct VisitorActivity { views: u64, clicks: u64 }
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
    kind = "account",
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
    kind = "account",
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
#[aggregate(kind = "account", id = String, events(FundsDeposited, FundsWithdrawn))]
pub struct Account { balance: i64 }
```

The macro generates:

- `enum AccountEvent { ... }`, for any of its events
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
    type UpdateEvent = AccountEvent;

    fn from_first_event(event: &Self::CreationEvent) -> Self {
        let mut this = Self::default();
        this.apply_event(event);
        this
    }

    fn apply_event(&mut self, event: &Self::UpdateEvent) {
        match event {
            AccountEvent::FundsDeposited(e) => Apply::apply(self, e),
            AccountEvent::FundsWithdrawn(e) => Apply::apply(self, e),
        }
    }
}
```

With `create(...)`, there are two more enums, each with the events of one list: `AccountCreationEvent` and `AccountUpdateEvent`. These are what `handle_create` and `handle` return. You rarely need to name them, as `.into()` converts to whichever is needed. Projections use `AccountEvent`.

### `event::Decode` Implementation

The generated enum supports replay/deserialisation from stored events by kind.

## Requirements

- Aggregate struct must implement `Default`, unless you use `create(...)`.
- Event types must implement `DomainEvent`.
- `Serialize + DeserializeOwned` on aggregate state is only required when using snapshots.

## Next

[Manual Implementation](manual-implementation.md) — Implementing without the macro
