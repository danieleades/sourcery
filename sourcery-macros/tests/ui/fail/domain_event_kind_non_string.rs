use sourcery_macros::DomainEvent;

#[derive(DomainEvent)]
#[event(kind = FundsDeposited)]
pub struct FundsDeposited {
    pub amount: i64,
}

fn main() {}
