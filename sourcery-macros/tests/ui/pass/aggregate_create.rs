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
event!(AccountClosed, "account-closed");
event!(FundsDeposited, "funds-deposited");

/// Nothing can come after the creation event.
#[derive(Aggregate)]
#[aggregate(kind = "unchanging", id = String, create(AccountOpened))]
pub struct Unchanging;

impl Create<AccountOpened> for Unchanging {
    fn create(_: &AccountOpened) -> Self {
        Self
    }
}

/// `FundsDeposited` can come first or later.
#[derive(Debug, PartialEq, Aggregate)]
#[aggregate(
    kind = "account",
    id = String,
    create(AccountOpened, FundsDeposited),
    events(FundsDeposited, AccountClosed)
)]
pub struct Account(&'static str);

impl Create<AccountOpened> for Account {
    fn create(_: &AccountOpened) -> Self {
        Self("opened")
    }
}

impl Create<FundsDeposited> for Account {
    fn create(_: &FundsDeposited) -> Self {
        Self("created by a deposit")
    }
}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, _: &FundsDeposited) {
        self.0 = "deposited";
    }
}

impl Apply<AccountClosed> for Account {
    fn apply(&mut self, _: &AccountClosed) {
        self.0 = "closed";
    }
}

fn main() {
    let _ = [
        AccountEvent::AccountOpened(AccountOpened),
        AccountEvent::FundsDeposited(FundsDeposited),
        AccountEvent::AccountClosed(AccountClosed),
    ];

    assert_eq!(Account::from_first_event(&AccountOpened.into()).0, "opened");
    let mut account = Account::from_first_event(&FundsDeposited.into());
    assert_eq!(account.0, "created by a deposit");
    account.apply_event(&FundsDeposited.into());
    assert_eq!(account.0, "deposited");
    account.apply_event(&AccountClosed.into());
    assert_eq!(account.0, "closed");
}
