# Manual Implementation

While `#[derive(Aggregate)]` handles most cases, you might implement the traits manually for:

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
#[aggregate(kind = "account", id = String, events(FundsDeposited, FundsWithdrawn))]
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
            _ => Err(event::DecodeError::UnexpectedKind {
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
    // Any event can come at any point. To allow only some of them at the start
    // of a stream, or only some later, use an enum of those.
    type CreationEvent = AccountEvent;
    type UpdateEvent = AccountEvent;
    type Id = String;

    fn from_first_event(event: &Self::CreationEvent) -> Self {
        let mut account = Self::default();
        account.apply_event(event);
        account
    }

    fn apply_event(&mut self, event: &Self::UpdateEvent) {
        match event {
            AccountEvent::Deposited(e) => self.balance += e.amount,
            AccountEvent::Withdrawn(e) => self.balance -= e.amount,
        }
    }
}
```

## Trade-offs

**You gain**: Custom enum structure, custom serialisation (compress/encrypt), fallback handling for unknown events, conditional replay logic.

**You lose**: More code to maintain, easy to introduce bugs in match arms, must keep `KINDS` in sync with `from_stored`.

## When to Go Manual

| Scenario | Recommendation |
|----------|----------------|
| Standard CRUD aggregate | Use derive macro |
| Learning the crate | Start with derive, then explore manual |
| Custom event serialisation | Manual |
| Dynamic event types | Manual |
| Unusual enum structure | Manual |

## Next

[Snapshots](../advanced/snapshots.md) — Optimising aggregate loading
