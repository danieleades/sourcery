extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{ApplyProjection, DomainEvent, Filters, Projection, event, projection};

use sourcery_macros::Projection;

#[derive(Default, Projection)]
#[projection(kind = "ledger")]
pub struct Ledger<T>
where
    T: Default + 'static,
{
    marker: std::marker::PhantomData<T>,
}

fn main() {}
