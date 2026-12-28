extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::DomainEvent;

use sourcery_macros::DomainEvent;

#[derive(DomainEvent)]
#[event(kind = "account.deposited")]
pub struct FundsDeposited {
    pub amount: i64,
}

#[derive(DomainEvent)]
#[event(kind = "account.closed")]
pub struct AccountClosed;

#[derive(DomainEvent)]
#[event(kind = "account.tagged")]
pub struct Tagged<T>
where
    T: Clone,
{
    pub tag: T,
}

fn main() {
    assert_eq!(FundsDeposited::KIND, "account.deposited");
    assert_eq!(AccountClosed::KIND, "account.closed");
    assert_eq!(Tagged::<u8>::KIND, "account.tagged");
}
