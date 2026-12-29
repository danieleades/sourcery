# Manual Implementation

While `#[derive(Aggregate)]` handles most cases, you might implement the traits manually for:

- Using an [event enum you already have](#using-an-existing-event-enum), for example from `cqrs-es`
- Custom serialisation logic
- Non-standard event routing
- Learning how the system works

## Side-by-Side Comparison

### With Derive Macro

```rust,ignore
use sourcery::{Aggregate, Apply, DomainEvent, Handle};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FundsDeposited { pub amount: i64 }

impl DomainEvent for FundsDeposited {
    const KIND: &'static str = "account.deposited";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FundsWithdrawn { pub amount: i64 }

impl DomainEvent for FundsWithdrawn {
    const KIND: &'static str = "account.withdrawn";
}

#[derive(Debug, Default, Serialize, Deserialize, Aggregate)]
#[aggregate(id = String, events(FundsDeposited, FundsWithdrawn))]
pub struct Account {
    balance: i64,
}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, e: &FundsDeposited) { self.balance += e.amount; }
}

impl Apply<FundsWithdrawn> for Account {
    fn apply(&mut self, e: &FundsWithdrawn) { self.balance -= e.amount; }
}
```

### Without Derive Macro

```rust,ignore
use sourcery::{Aggregate, DomainEvent, event};
use serde::{Deserialize, Serialize};

// Events (same as before)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FundsDeposited { pub amount: i64 }

impl DomainEvent for FundsDeposited {
    const KIND: &'static str = "account.deposited";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FundsWithdrawn { pub amount: i64 }

impl DomainEvent for FundsWithdrawn {
    const KIND: &'static str = "account.withdrawn";
}

// Manual event enum
#[derive(Clone, Debug)]
pub enum AccountEvent {
    Deposited(FundsDeposited),
    Withdrawn(FundsWithdrawn),
}

// From implementations for ergonomic .into()
impl From<FundsDeposited> for AccountEvent {
    fn from(e: FundsDeposited) -> Self { Self::Deposited(e) }
}

impl From<FundsWithdrawn> for AccountEvent {
    fn from(e: FundsWithdrawn) -> Self { Self::Withdrawn(e) }
}

// event::Kind for runtime kind dispatch
impl event::Kind for AccountEvent {
    fn kind(&self) -> &'static str {
        match self {
            Self::Deposited(_) => FundsDeposited::KIND,
            Self::Withdrawn(_) => FundsWithdrawn::KIND,
        }
    }
}

// Serialize — serialises only the inner event (no enum wrapper)
impl serde::Serialize for AccountEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Deposited(inner) => inner.serialize(serializer),
            Self::Withdrawn(inner) => inner.serialize(serializer),
        }
    }
}

// event::Decode for loading/deserialisation
impl event::Decode for AccountEvent {
    const KINDS: &'static [&'static str] = &[
        FundsDeposited::KIND,
        FundsWithdrawn::KIND,
    ];

    fn from_stored<S: event::Store>(
        stored: &event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &S,
    ) -> Result<Self, event::DecodeError<S::Error>> {
        match stored.kind.as_str() {
            FundsDeposited::KIND => Ok(Self::Deposited(
                store.decode_event(stored).map_err(event::DecodeError::Store)?
            )),
            FundsWithdrawn::KIND => Ok(Self::Withdrawn(
                store.decode_event(stored).map_err(event::DecodeError::Store)?
            )),
            _ => Err(event::DecodeError::UnknownKind {
                kind: stored.kind.clone(),
                expected: Self::KINDS,
            }),
        }
    }
}

// Aggregate struct
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Account {
    balance: i64,
}

// Manual Aggregate implementation
impl Aggregate for Account {
    const KIND: &'static str = "account";
    type Event = AccountEvent;
    // Any event can start a stream. To allow only some, use an enum of those.
    type CreationEvent = AccountEvent;
    type Id = String;

    fn from_first_event(event: &Self::CreationEvent) -> Self {
        let mut account = Self::default();
        account.apply_event(event);
        account
    }

    fn apply_event(&mut self, event: &Self::Event) {
        match event {
            AccountEvent::Deposited(e) => self.balance += e.amount,
            AccountEvent::Withdrawn(e) => self.balance -= e.amount,
        }
    }
}
```

## Using an Existing Event Enum

Libraries such as `cqrs-es` model the events of an aggregate as one enum. You can keep such an enum, with its serde derives, instead of splitting it into structs:

```rust,ignore
{{#include ../../../examples/existing_enum.rs:enum}}
```

Give each variant a kind, and decode the enum as a whole:

```rust,ignore
{{#include ../../../examples/existing_enum.rs:event_traits}}
```

The compiler checks that `kind()` covers every variant, but not that `KINDS` does. If you add a variant and forget its kind there, its events are saved but the aggregate then fails to load, and projections using `events::<AccountEvent>()` skip them.

The aggregate matches on the enum. Commands are handled as usual:

```rust,ignore
{{#include ../../../examples/existing_enum.rs:aggregate}}
```

A projection receives the enum too. The variants aren't types, so it can't select just one of them with `event::<E>()`, and `#[projection(events(...))]` doesn't accept the enum. Either follow one aggregate with `#[projection(aggregate = Account)]`, or implement `Projection` by hand to read them all:

```rust,ignore
{{#include ../../../examples/existing_enum.rs:projection}}
```

### What Is Stored

The derive macro's enum saves only the inner event, because `kind` already says which one it is. Serde's default for an enum is to put the variant name in the data as well, so each event is named twice:

| | `kind` | `data` |
|---|---|---|
| Generated by `#[derive(Aggregate)]` | `account.deposited` | `{"amount": 100}` |
| Existing enum | `account.deposited` | `{"Deposited": {"amount": 100}}` |

Decoding uses the name in the data, so **both names are permanent**. To rename a variant, keep the stored name with `#[serde(rename = "Deposited")]`. For the same reason, you can't later switch to `#[derive(Aggregate)]` without converting the stored data.

The full program is in [`examples/existing_enum.rs`](https://github.com/danieleades/sourcery/blob/main/examples/existing_enum.rs).

## Trade-offs

**You gain**: Custom enum structure, custom serialisation (compress/encrypt), fallback handling for unknown events, conditional replay logic.

**You lose**: More code to maintain, easy to introduce bugs in match arms, must keep `KINDS` in sync with `from_stored`.

## When to Go Manual

| Scenario | Recommendation |
|----------|----------------|
| Standard CRUD aggregate | Use derive macro |
| Learning the crate | Start with derive, then explore manual |
| Existing event enum | Manual |
| Custom event serialisation | Manual |
| Dynamic event types | Manual |
| Unusual enum structure | Manual |

## Next

[Snapshots](../advanced/snapshots.md) — Optimising aggregate loading
