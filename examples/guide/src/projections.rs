//! Code for `essentials/projections.md`.

// ANCHOR: balances
use std::collections::HashMap;

use sourcery::{ApplyProjection, EventContext, Projection};

use crate::bank::{
    Account, AccountEvent, FundsDeposited, FundsWithdrawn, RequestInfo, new_bank, open_account,
};

/// The balance of every account.
#[derive(Clone, Debug, Default, Projection)]
#[projection(
    kind = "balances",
    metadata = RequestInfo,
    events(FundsDeposited, FundsWithdrawn)
)]
pub struct Balances {
    pub by_account: HashMap<String, u64>,
}

impl ApplyProjection<FundsDeposited> for Balances {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsDeposited,
    ) {
        *self.by_account.entry(ctx.aggregate_id.clone()).or_default() += event.amount;
    }
}

impl ApplyProjection<FundsWithdrawn> for Balances {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsWithdrawn,
    ) {
        *self.by_account.entry(ctx.aggregate_id.clone()).or_default() -= event.amount;
    }
}
// ANCHOR_END: balances

// ANCHOR: summary
/// The details shown on the page of one account.
#[derive(Debug, Default, Projection)]
#[projection(kind = "account-summary", metadata = RequestInfo, aggregate = Account)]
pub struct AccountSummary {
    pub owner: String,
    pub balance: u64,
}

impl ApplyProjection<AccountEvent> for AccountSummary {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, String, RequestInfo>,
        event: &AccountEvent,
    ) {
        match event {
            AccountEvent::AccountOpened(event) => self.owner.clone_from(&event.owner),
            AccountEvent::FundsDeposited(event) => self.balance += event.amount,
            AccountEvent::FundsWithdrawn(event) => self.balance -= event.amount,
        }
    }
}
// ANCHOR_END: summary

#[tokio::test]
async fn projections_load() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;

    // ANCHOR: load
    let balances = bank.load_projection::<Balances>(&()).await?;
    // ANCHOR_END: load
    assert_eq!(balances.by_account[&id], 100);

    // ANCHOR: load_summary
    let summary = bank.load_projection::<AccountSummary>(&id).await?;
    // ANCHOR_END: load_summary
    assert_eq!((summary.owner.as_str(), summary.balance), ("Ada", 100));
    Ok(())
}
