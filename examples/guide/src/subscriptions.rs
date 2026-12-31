//! Code for `essentials/subscriptions.md`.

use tokio_stream::StreamExt as _;

use crate::{
    bank::{new_bank, open_account},
    projections::Balances,
};

#[tokio::test]
async fn stays_up_to_date() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;

    // ANCHOR: subscribe
    let balances = bank.subscribe::<Balances>(()).start().await?;

    // Whenever you need it
    let now: Balances = balances.current();
    // ANCHOR_END: subscribe
    assert_eq!(now.by_account[&id], 100);

    let stream = balances.updates().1;
    // ANCHOR: stop
    balances.stop().await?;
    // ANCHOR_END: stop
    assert_eq!(stream.collect::<Vec<_>>().await.len(), 0);
    Ok(())
}

#[tokio::test]
async fn follows_updates() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    open_account(&bank).await?;
    let balances = bank.subscribe::<Balances>(()).start().await?;
    let mut shown = 0;
    let mut show = |_: &Balances| shown += 1;

    let follow = async {
        // ANCHOR: updates
        let (now, mut updates) = balances.updates();
        show(&now);
        while let Some(changed) = updates.next().await {
            show(&changed);
        }
        // ANCHOR_END: updates
    };
    tokio::time::timeout(std::time::Duration::from_millis(50), follow)
        .await
        .expect_err("there are no more updates");
    assert_eq!(shown, 1);
    Ok(())
}
