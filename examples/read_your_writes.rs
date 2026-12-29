//! Read-your-writes example for subscription-fed read models.
//!
//! `load_projection` rebuilds from the event stream and already sees prior
//! writes. Consistency tokens are for live projections maintained by
//! `subscribe()`, where a command can commit just before the read side has
//! observed the event.
//!
//! Run with: `cargo run --example read_your_writes`

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, ApplyProjection, Create, Created, DomainEvent, EventContext, Handle,
    HandleCreate, Projection, Repository, store::inmemory,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.opened")]
pub struct AccountOpened {
    pub owner: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "account.deposited")]
pub struct FundsDeposited {
    pub amount: i64,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("deposit amount must be positive")]
pub struct NonPositiveDeposit;

#[derive(Default, Serialize, Deserialize, Aggregate)]
#[aggregate(
    id = String,
    error = NonPositiveDeposit,
    events(AccountOpened, FundsDeposited),
    create(AccountOpened)
)]
pub struct Account {
    balance: i64,
}

impl Create<AccountOpened> for Account {
    fn create(_event: &AccountOpened) -> Self {
        Self { balance: 0 }
    }
}

impl Apply<AccountOpened> for Account {
    fn apply(&mut self, _event: &AccountOpened) {
        self.balance = 0;
    }
}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, event: &FundsDeposited) {
        self.balance += event.amount;
    }
}

#[derive(Debug)]
pub struct OpenAccount {
    pub owner: String,
}

impl HandleCreate<OpenAccount> for Account {
    type HandleCreateError = Self::Error;

    fn handle_create(command: &OpenAccount) -> Result<Created<Self>, Self::HandleCreateError> {
        Ok(Created::new(AccountOpened {
            owner: command.owner.clone(),
        }))
    }
}

#[derive(Debug)]
pub struct Deposit {
    pub amount: i64,
}

impl Handle<Deposit> for Account {
    type HandleError = Self::Error;

    fn handle(&self, command: &Deposit) -> Result<Vec<Self::Event>, Self::HandleError> {
        if command.amount <= 0 {
            return Err(NonPositiveDeposit);
        }

        Ok(vec![
            FundsDeposited {
                amount: command.amount,
            }
            .into(),
        ])
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Projection)]
#[projection(events(AccountOpened, FundsDeposited))]
pub struct AccountBalances {
    balances: HashMap<String, i64>,
}

impl ApplyProjection<AccountOpened> for AccountBalances {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        _event: &AccountOpened,
    ) {
        self.balances.insert(ctx.aggregate_id.clone(), 0);
    }
}

impl ApplyProjection<FundsDeposited> for AccountBalances {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::Id, Self::Metadata>,
        event: &FundsDeposited,
    ) {
        *self.balances.entry(ctx.aggregate_id.clone()).or_default() += event.amount;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = inmemory::Store::<String, ()>::new();
    let repository = Repository::new(store);
    let account_id = "ACC-001".to_string();

    let subscription = repository.subscribe::<AccountBalances>(()).start().await?;

    let token = repository
        .create::<Account>(
            &account_id,
            &OpenAccount {
                owner: "Ada".to_string(),
            },
            &(),
        )
        .tracked()
        .execute()
        .await?;
    let balances = subscription.read_after(token).await?;
    println!(
        "Opened account; balance is {}",
        balances.balances[&account_id]
    );
    assert_eq!(balances.balances[&account_id], 0);

    let token = repository
        .update::<Account>(&account_id, &Deposit { amount: 100 }, &())
        .tracked()
        .execute()
        .await?;
    let balances = subscription.read_after(token).await?;
    println!(
        "Deposited funds; balance is {}",
        balances.balances[&account_id]
    );
    assert_eq!(balances.balances[&account_id], 100);

    subscription.stop().await?;

    Ok(())
}
