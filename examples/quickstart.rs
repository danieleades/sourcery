//! The guide's quick start: a bank account.
//!
//! Run with: `cargo run --example quickstart`

// ANCHOR: imports
use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, ApplyProjection, Create, Created, DomainEvent, EventContext, Handle,
    HandleCreate, Projection, Repository, event::inmemory,
};
// ANCHOR_END: imports

// ANCHOR: events
#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.opened")]
pub struct AccountOpened {
    pub initial_deposit: u64,
}

#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.withdrawn")]
pub struct FundsWithdrawn {
    pub amount: u64,
}
// ANCHOR_END: events

// ANCHOR: metadata
#[derive(Clone, Serialize, Deserialize)]
pub struct RequestInfo {
    pub user: String,
}
// ANCHOR_END: metadata

// ANCHOR: aggregate
#[derive(Aggregate)]
#[aggregate(
    kind = "account",
    id = String,
    create(AccountOpened),
    events(FundsWithdrawn)
)]
pub struct Account {
    balance: u64,
}

impl Create<AccountOpened> for Account {
    fn create(event: &AccountOpened) -> Self {
        Self {
            balance: event.initial_deposit,
        }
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
    pub initial_deposit: u64,
}

impl HandleCreate<OpenAccount> for Account {
    // Opening an account can't fail
    type Error = !;

    fn handle_create(command: &OpenAccount) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(AccountOpened {
            initial_deposit: command.initial_deposit,
        }))
    }
}
// ANCHOR_END: open

// ANCHOR: withdraw
pub struct Withdraw {
    pub amount: u64,
}

#[derive(Debug, thiserror::Error)]
#[error("the balance is only {balance}")]
pub struct InsufficientFunds {
    balance: u64,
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

// ANCHOR: projection
/// The total balance of every account.
#[derive(Default, Projection)]
#[projection(
    kind = "total-balance",
    metadata = RequestInfo,
    events(AccountOpened, FundsWithdrawn)
)]
pub struct TotalBalance {
    pub amount: u64,
}

impl ApplyProjection<AccountOpened> for TotalBalance {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, String, RequestInfo>,
        event: &AccountOpened,
    ) {
        self.amount += event.initial_deposit;
    }
}

impl ApplyProjection<FundsWithdrawn> for TotalBalance {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsWithdrawn,
    ) {
        self.amount -= event.amount;
    }
}
// ANCHOR_END: projection

// ANCHOR: main
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bank = Repository::new(inmemory::Store::new());

    let id = "ACC-001".to_string();
    let request = RequestInfo {
        user: "ada".to_string(),
    };

    bank.create::<Account>(&id, &request)
        .execute(&OpenAccount {
            initial_deposit: 100,
        })
        .await?;
    bank.update::<Account>(&id, &request)
        .execute(&Withdraw { amount: 30 })
        .await?;

    let total = bank.load_projection::<TotalBalance>(&()).await?;
    println!("Total balance: {}", total.amount);
    Ok(())
}
// ANCHOR_END: main
