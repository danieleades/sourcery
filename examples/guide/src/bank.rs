//! The bank that most pages use.

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, Create, Created, DomainEvent, Handle, HandleCreate, Repository,
    event::inmemory,
};

// ANCHOR: events
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.opened")]
pub struct AccountOpened {
    pub owner: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.deposited")]
pub struct FundsDeposited {
    pub amount: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.withdrawn")]
pub struct FundsWithdrawn {
    pub amount: u64,
}
// ANCHOR_END: events

// ANCHOR: aggregate
#[derive(Debug, Serialize, Deserialize, Aggregate)]
#[aggregate(
    kind = "account",
    id = String,
    create(AccountOpened),
    events(FundsDeposited, FundsWithdrawn),
    derives(Debug, PartialEq, Eq)
)]
pub struct Account {
    pub balance: u64,
}

impl Create<AccountOpened> for Account {
    fn create(_event: &AccountOpened) -> Self {
        Self { balance: 0 }
    }
}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, event: &FundsDeposited) {
        self.balance += event.amount;
    }
}

impl Apply<FundsWithdrawn> for Account {
    fn apply(&mut self, event: &FundsWithdrawn) {
        self.balance -= event.amount;
    }
}
// ANCHOR_END: aggregate

// ANCHOR: open
pub struct OpenAccount {
    pub owner: String,
}

impl HandleCreate<OpenAccount> for Account {
    type Error = !;

    fn handle_create(command: &OpenAccount) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(AccountOpened {
            owner: command.owner.clone(),
        }))
    }
}
// ANCHOR_END: open

pub struct Deposit {
    pub amount: u64,
}

impl Handle<Deposit> for Account {
    type Error = !;

    fn handle(&self, command: &Deposit) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        let amount = command.amount;
        Ok(vec![FundsDeposited { amount }.into()])
    }
}

// ANCHOR: withdraw
pub struct Withdraw {
    pub amount: u64,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the balance is only {balance}")]
pub struct InsufficientFunds {
    pub balance: u64,
}

impl Handle<Withdraw> for Account {
    type Error = InsufficientFunds;

    fn handle(&self, command: &Withdraw) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        let amount = command.amount;
        if amount > self.balance {
            return Err(InsufficientFunds {
                balance: self.balance,
            });
        }
        Ok(vec![FundsWithdrawn { amount }.into()])
    }
}
// ANCHOR_END: withdraw

// ANCHOR: metadata
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RequestInfo {
    pub user: String,
    pub request_id: String,
}
// ANCHOR_END: metadata

// ANCHOR: bank
pub type Bank = Repository<inmemory::Store<String, RequestInfo>>;

pub fn new_bank() -> Bank {
    Repository::new(inmemory::Store::new())
}
// ANCHOR_END: bank

/// Metadata for the tests.
pub fn request() -> RequestInfo {
    RequestInfo {
        user: "ada".to_string(),
        request_id: "req-1".to_string(),
    }
}

/// An account to use in the tests, with a balance of 100.
pub async fn open_account(bank: &Bank) -> Result<String, Box<dyn std::error::Error>> {
    let id = "ACC-001".to_string();
    let request = request();
    bank.create::<Account>(&id, &request)
        .execute(&OpenAccount {
            owner: "Ada".to_string(),
        })
        .await?;
    bank.update::<Account>(&id, &request)
        .execute(&Deposit { amount: 100 })
        .await?;
    Ok(id)
}
