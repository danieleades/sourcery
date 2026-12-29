//! Using an event enum you already have, for example from `cqrs-es`, instead of
//! a struct per event.
//!
//! Run with: `cargo run --example existing_enum`

use serde::{Deserialize, Serialize};
use serde_json::json;
use sourcery::{
    Aggregate, ApplyProjection, Created, EventContext, Handle, HandleCreate, Projection,
    Repository,
    event::{self, Store as _, inmemory},
    projection,
};
use tokio_stream::StreamExt as _;

// ANCHOR: enum
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountEvent {
    Opened { owner: String },
    Deposited { amount: i64 },
    Closed,
}
// ANCHOR_END: enum

// ANCHOR: event_traits
impl event::Kind for AccountEvent {
    fn kind(&self) -> &'static str {
        match self {
            Self::Opened { .. } => "account.opened",
            Self::Deposited { .. } => "account.deposited",
            Self::Closed => "account.closed",
        }
    }
}

impl event::Decode for AccountEvent {
    const KINDS: &'static [&'static str] =
        &["account.opened", "account.deposited", "account.closed"];

    fn from_stored<S: event::Store>(
        stored: &event::Envelope<S::Id, S::Position, S::Data, S::Metadata>,
        store: &S,
    ) -> Result<Self, event::DecodeError<S::Error>> {
        if !Self::KINDS.contains(&stored.kind.as_str()) {
            return Err(event::DecodeError::UnknownKind {
                kind: stored.kind.clone(),
                expected: Self::KINDS,
            });
        }
        store
            .decode_event(stored)
            .map_err(event::DecodeError::Store)
    }
}
// ANCHOR_END: event_traits

// ANCHOR: aggregate
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Account {
    owner: String,
    balance: i64,
    closed: bool,
}

impl Aggregate for Account {
    type CreationEvent = AccountEvent;
    type Event = AccountEvent;
    type Id = String;

    const KIND: &'static str = "account";

    fn from_first_event(event: &AccountEvent) -> Self {
        let mut account = Self::default();
        account.apply_event(event);
        account
    }

    fn apply_event(&mut self, event: &AccountEvent) {
        match event {
            AccountEvent::Opened { owner } => self.owner.clone_from(owner),
            AccountEvent::Deposited { amount } => self.balance += amount,
            AccountEvent::Closed => self.closed = true,
        }
    }
}

pub struct Open {
    pub owner: String,
}

impl HandleCreate<Open> for Account {
    type Error = !;

    fn handle_create(command: &Open) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(AccountEvent::Opened {
            owner: command.owner.clone(),
        }))
    }
}
// ANCHOR_END: aggregate

#[derive(Debug, thiserror::Error)]
#[error("the account is closed")]
pub struct AccountClosed;

pub struct Deposit {
    pub amount: i64,
}

impl Handle<Deposit> for Account {
    type Error = AccountClosed;

    fn handle(&self, command: &Deposit) -> Result<Vec<AccountEvent>, AccountClosed> {
        if self.closed {
            return Err(AccountClosed);
        }
        Ok(vec![AccountEvent::Deposited {
            amount: command.amount,
        }])
    }
}

pub struct Close;

impl Handle<Close> for Account {
    type Error = AccountClosed;

    fn handle(&self, _: &Close) -> Result<Vec<AccountEvent>, AccountClosed> {
        if self.closed {
            return Err(AccountClosed);
        }
        Ok(vec![AccountEvent::Closed])
    }
}

// ANCHOR: projection
#[derive(Debug, Default)]
pub struct TotalDeposits {
    pub total: i64,
}

impl Projection for TotalDeposits {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "total-deposits";

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        projection::Filters::new().events::<AccountEvent>()
    }
}

impl ApplyProjection<AccountEvent> for TotalDeposits {
    fn apply_projection(&mut self, _: EventContext<'_, String, ()>, event: &AccountEvent) {
        if let AccountEvent::Deposited { amount } = event {
            self.total += amount;
        }
    }
}
// ANCHOR_END: projection

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let repository = Repository::new(inmemory::Store::new());
    let id = "ACC-001".to_string();

    let owner = "Ada".to_string();
    repository
        .create::<Account>(&id, &())
        .execute(&Open { owner })
        .await?;
    repository
        .update::<Account>(&id, &())
        .execute(&Deposit { amount: 100 })
        .await?;
    repository
        .update::<Account>(&id, &())
        .execute(&Close)
        .await?;

    // Both of these decode the stored events back into the enum.
    let account = repository.load::<Account>(&id).await?;
    assert_eq!(
        account,
        Some(Account {
            owner: "Ada".to_string(),
            balance: 100,
            closed: true,
        })
    );
    let deposits = repository.load_projection::<TotalDeposits>(&()).await?;
    assert_eq!(deposits.total, 100);

    // Serde writes the variant's name in the data, in addition to the kind.
    let stored = repository
        .event_store()
        .load_events(&[event::Filter::for_stream(Account::KIND, id)])
        .collect::<Result<Vec<_>, _>>()
        .await?;
    for event in &stored {
        println!("{:<18} {}", event.kind, event.data);
    }
    let data: Vec<_> = stored.into_iter().map(|event| event.data).collect();
    assert_eq!(
        data,
        [
            json!({"Opened": {"owner": "Ada"}}),
            json!({"Deposited": {"amount": 100}}),
            json!("Closed"),
        ]
    );

    Ok(())
}

#[test]
fn runs() {
    main().unwrap();
}
