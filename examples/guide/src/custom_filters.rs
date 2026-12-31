//! Code for `advanced/custom-filters.md`.

use sourcery::{
    ApplyProjection, EventContext, Projection, React, Reactor, event, projection, reactor,
};

use crate::{
    bank::{
        Account, FundsDeposited, FundsWithdrawn, RequestInfo, Withdraw, new_bank, open_account,
        request,
    },
    reactors::Mailer,
};

// ANCHOR: projection
/// How much was paid into each of two accounts.
pub struct Comparison {
    left: String,
    pub left_total: u64,
    pub right_total: u64,
}

impl Projection for Comparison {
    type AggregateId = String;
    type InstanceId = (String, String);
    type Metadata = RequestInfo;

    const KIND: &'static str = "comparison";

    fn init((left, _): &Self::InstanceId) -> Self {
        Self {
            left: left.clone(),
            left_total: 0,
            right_total: 0,
        }
    }

    fn filters<S>((left, right): &Self::InstanceId) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = RequestInfo>,
    {
        projection::Filters::new()
            .event_for::<Account, FundsDeposited>(left)
            .event_for::<Account, FundsDeposited>(right)
    }
}

impl ApplyProjection<FundsDeposited> for Comparison {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsDeposited,
    ) {
        if *ctx.aggregate_id == self.left {
            self.left_total += event.amount;
        } else {
            self.right_total += event.amount;
        }
    }
}
// ANCHOR_END: projection

// ANCHOR: reactor
/// Reports withdrawals from one account.
pub struct WithdrawalAlerts {
    pub account_id: String,
    pub mailer: Mailer,
}

impl Reactor for WithdrawalAlerts {
    type AggregateId = String;
    type InstanceId = String;
    type Metadata = RequestInfo;

    const KIND: &'static str = "withdrawal-alerts";

    fn instance_id(&self) -> &String {
        &self.account_id
    }

    fn filters<S>(account_id: &String) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = RequestInfo>,
    {
        reactor::Filters::new().event_for::<Account, FundsWithdrawn>(account_id)
    }
}
// ANCHOR_END: reactor

impl React<FundsWithdrawn> for WithdrawalAlerts {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsWithdrawn,
    ) -> Result<(), reactor::Failure> {
        let text = format!("{} left {}", event.amount, ctx.aggregate_id);
        self.mailer
            .send(ctx.event_id, &text)
            .await
            .map_err(reactor::Failure::retry)
    }
}

#[tokio::test]
async fn compares() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;

    // ANCHOR: load
    let ids = ("ACC-001".to_string(), "ACC-002".to_string());
    let comparison = bank.load_projection::<Comparison>(&ids).await?;
    // ANCHOR_END: load
    assert_eq!((comparison.left_total, comparison.right_total), (100, 0));

    bank.update::<Account>(&id, &request())
        .execute(&Withdraw { amount: 30 })
        .await?;
    let mailer = Mailer::default();
    let alerts = WithdrawalAlerts {
        account_id: id,
        mailer: mailer.clone(),
    };
    bank.react(alerts).start().await?.caught_up().await?;
    assert_eq!(mailer.sent(), ["30 left ACC-001"]);
    Ok(())
}
