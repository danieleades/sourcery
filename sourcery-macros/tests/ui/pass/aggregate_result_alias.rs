//! The derive works in a module that has its own `Result`.

extern crate self as sourcery;
extern crate serde_json;

#[path = "../common.rs"]
mod support;

use serde::{Deserialize, Serialize};
use sourcery_macros::Aggregate;
pub use support::{Aggregate, Apply, Create, Decode, DomainEvent, event};

pub type Result<T> = std::result::Result<T, std::io::Error>;

#[derive(Clone, Serialize, Deserialize)]
pub struct FundsDeposited;

impl DomainEvent for FundsDeposited {
    const KIND: &'static str = "funds-deposited";
}

#[derive(Default, Aggregate)]
#[aggregate(kind = "account", id = String, events(FundsDeposited))]
pub struct Account;

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, _: &FundsDeposited) {}
}

fn main() {}
