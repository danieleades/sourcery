extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{Aggregate, Apply, Projection, event, projection};

use serde::{Deserialize, Serialize};
use sourcery_macros::Aggregate;

#[derive(Clone, Serialize, Deserialize)]
pub struct FundsDeposited {
    pub amount: i64,
}

impl FundsDeposited {
    pub const KIND: &'static str = "funds-deposited";
}

#[derive(Aggregate)]
#[aggregate(kind = "account", id = String, events(FundsDeposited), event_enum = EventEnum)]
pub struct Account {}

impl Apply<FundsDeposited> for Account {
    fn apply(&mut self, _event: &FundsDeposited) {}
}

fn main() {}
