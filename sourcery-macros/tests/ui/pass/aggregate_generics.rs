extern crate self as sourcery;
extern crate serde_json;

#[path = "../common.rs"]
mod support;

pub use support::{event, Aggregate, Apply, Create, Decode, Projection, projection};

use event::DomainEvent;
use serde::{Deserialize, Serialize};
use sourcery_macros::Aggregate;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountOpened;

impl DomainEvent for AccountOpened {
    const KIND: &'static str = "account-opened";
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FundsDeposited {
    pub amount: i64,
}

impl DomainEvent for FundsDeposited {
    const KIND: &'static str = "funds-deposited";
}

#[derive(Aggregate)]
#[aggregate(kind = "account", id = String, create(AccountOpened), events(FundsDeposited))]
pub struct Account<'a, T> {
    marker: std::marker::PhantomData<&'a T>,
}

impl<'a, T> Apply<FundsDeposited> for Account<'a, T> {
    fn apply(&mut self, _event: &FundsDeposited) {}
}

impl<'a, T> Create<AccountOpened> for Account<'a, T> {
    fn create(_event: &AccountOpened) -> Self {
        Self {
            marker: std::marker::PhantomData,
        }
    }
}

fn main() {}
