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
#[reactor(kind = "webhook", events(OrderPlaced))]
pub struct Webhook {
    #[reactor(instance_id)]
    host: String,
    #[reactor(instance_id)]
    path: String,
}

impl React<OrderPlaced> for Webhook {}

fn main() {}
