//! Code for `advanced/snapshots.md`.

use serde::{Deserialize, Serialize};
use sourcery::{ApplyProjection, EventContext, Projection, Repository, event, snapshot};

use crate::bank::{Account, FundsDeposited, RequestInfo, open_account};

// ANCHOR: projection
#[derive(Clone, Default, Serialize, Deserialize, Projection)]
#[projection(kind = "total-deposits", metadata = RequestInfo, events(FundsDeposited))]
pub struct TotalDeposits {
    pub total: u64,
}
// ANCHOR_END: projection

impl ApplyProjection<FundsDeposited> for TotalDeposits {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsDeposited,
    ) {
        self.total += event.amount;
    }
}

#[tokio::test]
async fn aggregates() -> Result<(), Box<dyn std::error::Error>> {
    let events = event::inmemory::Store::<String, RequestInfo>::new();
    // ANCHOR: aggregates
    let snapshots = snapshot::inmemory::Store::new();

    let bank = Repository::new(events).with_snapshots(snapshots, snapshot::Policy::Every(100));
    // ANCHOR_END: aggregates
    assert!(bank.load::<Account>(&"none".to_string()).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn projections() -> Result<(), Box<dyn std::error::Error>> {
    let bank = crate::bank::new_bank();
    open_account(&bank).await?;

    // ANCHOR: load
    let snapshots = snapshot::inmemory::Store::new();

    let total = bank
        .load_projection_with_snapshot::<TotalDeposits, _>(
            &(),
            &snapshots,
            snapshot::Policy::Every(100),
        )
        .await?;
    // ANCHOR_END: load
    assert_eq!(total.total, 100);

    // ANCHOR: subscribe
    let total = bank
        .subscribe::<TotalDeposits>(())
        .with_snapshots(snapshots, snapshot::Policy::Every(100))
        .start()
        .await?;
    // ANCHOR_END: subscribe
    assert_eq!(total.current().total, 100);
    Ok(())
}
