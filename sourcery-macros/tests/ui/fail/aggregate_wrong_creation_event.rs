extern crate self as sourcery;
extern crate serde_json;

#[path = "../common.rs"]
mod support;

use serde::{Deserialize, Serialize};
use sourcery_macros::Aggregate;
pub use support::{
    Aggregate, Apply, Create, Created, DomainEvent, ProjectionEvent, codec, event, store,
};

#[derive(Clone, Serialize, Deserialize)]
pub struct AccountOpened;

impl DomainEvent for AccountOpened {
    const KIND: &'static str = "account-opened";
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FundsDeposited;

impl DomainEvent for FundsDeposited {
    const KIND: &'static str = "funds-deposited";
}

#[derive(Aggregate)]
#[aggregate(
    id = String,
    error = String,
    events(AccountOpened, FundsDeposited),
    create(AccountOpened)
)]
pub struct Account;

impl Create<AccountOpened> for Account {
    fn create(_: &AccountOpened) -> Self {
        Self
    }
}

impl Apply<AccountOpened> for Account {
    fn apply(&mut self, _: &AccountOpened) {}
}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, _: &FundsDeposited) {}
}

fn main() {
    let _ = Created::<Account>::new(AccountOpened);
    let _ = Created::<Account>::new(FundsDeposited);
}
