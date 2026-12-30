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

pub struct RequestContext;

#[derive(Reactor)]
#[reactor(kind = "shipping", events(OrderPlaced))]
pub struct Shipping;

impl React<OrderPlaced> for Shipping {}

#[derive(Reactor)]
#[reactor(
    kind = "store.audit",
    aggregate_id = u64,
    metadata = RequestContext,
    events(OrderPlaced)
)]
pub struct Audit<T>
where
    T: Send + Sync + 'static,
{
    log: T,
}

impl<T: Send + Sync + 'static> React<OrderPlaced> for Audit<T> {}

fn main() {
    assert_eq!(Shipping::KIND, "shipping");
    assert_eq!(Audit::<()>::KIND, "store.audit");
}
