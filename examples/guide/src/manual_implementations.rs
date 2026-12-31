//! Code for `reference/manual-implementations.md`.

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, DomainEvent, Repository, event, event::inmemory, test::RepositoryExt as _,
};

// ANCHOR: event
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FundsDeposited {
    pub amount: u64,
}

impl DomainEvent for FundsDeposited {
    const KIND: &'static str = "account.deposited";
}
// ANCHOR_END: event

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FundsWithdrawn {
    pub amount: u64,
}

impl DomainEvent for FundsWithdrawn {
    const KIND: &'static str = "account.withdrawn";
}

// ANCHOR: enum
/// Any event of an account.
#[derive(Clone, Debug)]
pub enum AccountEvent {
    Deposited(FundsDeposited),
    Withdrawn(FundsWithdrawn),
}

// So that handlers can use `.into()`.
impl From<FundsDeposited> for AccountEvent {
    fn from(event: FundsDeposited) -> Self {
        Self::Deposited(event)
    }
}

impl From<FundsWithdrawn> for AccountEvent {
    fn from(event: FundsWithdrawn) -> Self {
        Self::Withdrawn(event)
    }
}
// ANCHOR_END: enum

// ANCHOR: save
impl event::Kind for AccountEvent {
    fn kind(&self) -> &'static str {
        match self {
            Self::Deposited(_) => FundsDeposited::KIND,
            Self::Withdrawn(_) => FundsWithdrawn::KIND,
        }
    }
}

// Only the event itself is saved, because its kind is stored separately.
impl Serialize for AccountEvent {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Deposited(event) => event.serialize(serializer),
            Self::Withdrawn(event) => event.serialize(serializer),
        }
    }
}
// ANCHOR_END: save

// ANCHOR: decode
impl event::Decode for AccountEvent {
    const KINDS: &'static [&'static str] = &[FundsDeposited::KIND, FundsWithdrawn::KIND];

    fn from_stored<S: event::Store>(
        stored: &event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &S,
    ) -> Result<Self, event::DecodeError<S::Error>> {
        match stored.kind.as_str() {
            FundsDeposited::KIND => store.decode_event(stored).map(Self::Deposited),
            FundsWithdrawn::KIND => store.decode_event(stored).map(Self::Withdrawn),
            _ => {
                return Err(event::DecodeError::UnexpectedKind {
                    kind: stored.kind.clone(),
                    expected: Self::KINDS,
                });
            }
        }
        .map_err(event::DecodeError::Store)
    }
}
// ANCHOR_END: decode

// ANCHOR: aggregate
#[derive(Debug, Default)]
pub struct Account {
    pub balance: u64,
}

impl Aggregate for Account {
    // To allow only some events first, or only some later, use an enum of
    // those.
    type CreationEvent = AccountEvent;
    type Event = AccountEvent;
    type Id = String;
    type UpdateEvent = AccountEvent;

    const KIND: &'static str = "account";

    fn from_first_event(event: &AccountEvent) -> Self {
        let mut account = Self::default();
        account.apply_event(event);
        account
    }

    fn apply_event(&mut self, event: &AccountEvent) {
        match event {
            AccountEvent::Deposited(event) => self.balance += event.amount,
            AccountEvent::Withdrawn(event) => self.balance -= event.amount,
        }
    }
}
// ANCHOR_END: aggregate

#[tokio::test]
async fn loads() -> Result<(), Box<dyn std::error::Error>> {
    let bank = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "ACC-001".to_string();
    let events = vec![
        FundsDeposited { amount: 100 }.into(),
        FundsWithdrawn { amount: 30 }.into(),
    ];
    bank.seed_events::<Account>(&id, events).await?;
    let account = bank.load::<Account>(&id).await?;
    assert_eq!(account.map(|account| account.balance), Some(70));
    Ok(())
}
