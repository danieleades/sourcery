extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{Aggregate, Apply, Projection, event, projection};

use sourcery_macros::Aggregate;

#[derive(Aggregate)]
#[aggregate(kind = "account", id = String, events())]
pub struct Account {}

fn main() {}
