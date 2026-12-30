extern crate self as sourcery;
extern crate serde_json;

#[path = "../common.rs"]
mod support;

use serde::{Deserialize, Serialize};
use sourcery_macros::Aggregate;
pub use support::{Aggregate, Apply, Create, Decode, DomainEvent, event};

macro_rules! event {
    ($name:ident, $kind:literal) => {
        #[derive(Clone, Serialize, Deserialize)]
        pub struct $name;

        impl DomainEvent for $name {
            const KIND: &'static str = $kind;
        }
    };
}
event!(AccountOpened, "account-opened");
event!(AccountImported, "account-imported");
event!(FundsDeposited, "funds-deposited");

/// The creation event doesn't need `Apply`.
#[derive(Aggregate)]
#[aggregate(id = String, create(AccountOpened))]
pub struct Unchanging;

impl Create<AccountOpened> for Unchanging {
    fn create(_: &AccountOpened) -> Self {
        Self
    }
}

#[derive(Debug, PartialEq, Aggregate)]
#[aggregate(
    id = String,
    create(AccountOpened, AccountImported),
    events(FundsDeposited)
)]
pub struct Account(u32);

impl Create<AccountOpened> for Account {
    fn create(_: &AccountOpened) -> Self {
        Self(0)
    }
}

impl Create<AccountImported> for Account {
    fn create(_: &AccountImported) -> Self {
        Self(100)
    }
}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, _: &FundsDeposited) {
        self.0 += 1;
    }
}

fn main() {
    let mut account = Account::from_first_event(&AccountImported.into());
    assert_eq!(account, Account(100));
    account.apply_event(&FundsDeposited.into());
    assert_eq!(account, Account(101));

    // A later creation event starts afresh.
    account.apply_event(&AccountOpened.into());
    assert_eq!(account, Account(0));
}
