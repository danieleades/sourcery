extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{codec, event, store, Aggregate, Apply, ApplyProjection, Create, DomainEvent, Filters, Projection, ProjectionEvent};

use serde::{Deserialize, Serialize};
use sourcery_macros::{Aggregate, Projection};

#[derive(Clone, Serialize, Deserialize)]
pub struct Deposited;

impl DomainEvent for Deposited {
    const KIND: &'static str = "deposited";
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OrderPlaced;

impl DomainEvent for OrderPlaced {
    const KIND: &'static str = "order-placed";
}

#[derive(Default, Aggregate)]
#[aggregate(id = String, error = String, events(Deposited))]
pub struct Account;

impl Apply<Deposited> for Account {
    fn apply(&mut self, _event: &Deposited) {}
}

#[derive(Default, Projection)]
#[projection(aggregate = Account, events(OrderPlaced))]
pub struct Balance;

impl ApplyProjection<OrderPlaced> for Balance {
    fn apply_projection(&mut self, _id: &String, _event: &OrderPlaced, _metadata: &()) {}
}

fn main() {}
