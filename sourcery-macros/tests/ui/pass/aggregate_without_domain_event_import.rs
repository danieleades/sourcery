extern crate self as sourcery;

#[path = "../common.rs"]
mod support;

pub use support::{event, store, Aggregate, Apply, Create, DomainEvent, ProjectionEvent};

mod events {
    #[derive(Clone, serde::Serialize, serde::Deserialize)]
    pub struct FundsDeposited;

    impl crate::DomainEvent for FundsDeposited {
        const KIND: &'static str = "funds-deposited";
    }
}

mod account {
    // `DomainEvent` is deliberately not in scope here.
    use sourcery_macros::Aggregate;

    use crate::events::FundsDeposited;

    #[derive(Default, Aggregate)]
    #[aggregate(id = String, error = String, events(FundsDeposited))]
    pub struct Account;

    impl crate::Apply<FundsDeposited> for Account {
        fn apply(&mut self, _event: &FundsDeposited) {}
    }
}

fn main() {
    let _ = account::Account;
}
