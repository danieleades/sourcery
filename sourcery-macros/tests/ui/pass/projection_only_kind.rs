extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{Aggregate, Apply, Filters, Projection, event, projection};

use sourcery_macros::Projection;

#[derive(Default, Projection)]
#[projection(kind = "account-ledger")]
pub struct AccountLedger {}

fn main() {}
