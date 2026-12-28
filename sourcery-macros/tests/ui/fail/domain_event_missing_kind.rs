use sourcery_macros::DomainEvent;

#[derive(DomainEvent)]
pub struct FundsDeposited {
    pub amount: i64,
}

fn main() {}
