extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{store, ApplyProjection, DomainEvent, Filters, Projection};

use sourcery_macros::Projection;

#[derive(Default, Projection)]
pub struct Ledger<T>
where
    T: Default + 'static,
{
    marker: std::marker::PhantomData<T>,
}

fn main() {}
