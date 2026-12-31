//! Code for `essentials/aggregates.md`, `essentials/commands.md` and
//! `essentials/metadata.md`.

use serde::{Deserialize, Serialize};
use sourcery::{Aggregate, Apply, ApplyProjection, Created, DomainEvent, EventContext, Projection};

use crate::bank::{
    Account, AccountOpened, Bank, Deposit, FundsDeposited, OpenAccount, RequestInfo, new_bank,
};

#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "page.viewed")]
pub struct PageViewed;

#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "link.clicked")]
pub struct LinkClicked;

// ANCHOR: any_first
#[derive(Default, Aggregate)]
#[aggregate(kind = "visitor", id = String, events(PageViewed, LinkClicked))]
pub struct Visitor {
    views: u64,
    clicks: u64,
}
// ANCHOR_END: any_first

impl Apply<PageViewed> for Visitor {
    fn apply(&mut self, _event: &PageViewed) {
        self.views += 1;
    }
}

impl Apply<LinkClicked> for Visitor {
    fn apply(&mut self, _event: &LinkClicked) {
        self.clicks += 1;
    }
}

// ANCHOR: ctx_metadata
/// Who has paid money in, and how much.
#[derive(Debug, Default, Projection)]
#[projection(kind = "deposit-log", metadata = RequestInfo, events(FundsDeposited))]
pub struct DepositLog {
    pub lines: Vec<String>,
}

impl ApplyProjection<FundsDeposited> for DepositLog {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsDeposited,
    ) {
        let user = &ctx.metadata.user;
        self.lines
            .push(format!("{user} deposited {}", event.amount));
    }
}
// ANCHOR_END: ctx_metadata

/// Runs the commands shown in the guide.
pub async fn run(bank: &Bank) -> Result<(), Box<dyn std::error::Error>> {
    // ANCHOR: request
    let request = RequestInfo {
        user: "ada".to_string(),
        request_id: "req-1".to_string(),
    };
    // ANCHOR_END: request
    // ANCHOR: execute
    let id = "ACC-001".to_string();

    // A new account
    bank.create::<Account>(&id, &request)
        .execute(&OpenAccount {
            owner: "Ada".to_string(),
        })
        .await?;

    // An existing one
    bank.update::<Account>(&id, &request)
        .execute(&Deposit { amount: 100 })
        .await?;
    // ANCHOR_END: execute

    // ANCHOR: load
    let account: Option<Account> = bank.load(&id).await?;
    // ANCHOR_END: load
    assert_eq!(account.map(|account| account.balance), Some(100));

    let log = bank.load_projection::<DepositLog>(&()).await?;
    assert_eq!(log.lines, ["ada deposited 100"]);
    Ok(())
}

#[tokio::test]
async fn commands_run() -> Result<(), Box<dyn std::error::Error>> {
    run(&new_bank()).await
}

#[test]
fn creation_can_save_several_events() {
    let owner = "Ada".to_string();
    // ANCHOR: several
    let _created: Created<Account> =
        Created::new(AccountOpened { owner }).and(FundsDeposited { amount: 100 });
    // ANCHOR_END: several
}

#[test]
fn any_event_can_come_first() {
    let mut visitor = Visitor::from_first_event(&LinkClicked.into());
    visitor.apply_event(&PageViewed.into());
    assert_eq!((visitor.views, visitor.clicks), (1, 1));
}
