extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{codec, store, Aggregate, Apply, Projection};

use sourcery_macros::Aggregate;

#[derive(Aggregate)]
#[aggregate(id = String, events())]
pub struct Account {}

fn main() {}
