extern crate self as sourcery;
extern crate serde_json;

#[path = "../common.rs"]
mod support;

use serde::{Deserialize, Serialize};
use sourcery_macros::Reactor;
pub use support::{DomainEvent, React, Reactor, event, reactor};

#[derive(Clone, Serialize, Deserialize)]
pub struct OrderPlaced;

impl DomainEvent for OrderPlaced {
    const KIND: &'static str = "order-placed";
}

#[derive(Reactor)]
#[reactor(kind = "shipping", events(OrderPlaced))]
pub struct Shipping;

fn main() {}
