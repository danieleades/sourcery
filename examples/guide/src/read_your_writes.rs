//! Code for `advanced/read-your-writes.md`.

use std::time::Duration;

use sourcery::{
    event::inmemory,
    subscription::{ConsistencyToken, Running},
};

use crate::{
    bank::{Account, Bank, Deposit, RequestInfo, new_bank, open_account, request},
    projections::Balances,
};

#[tokio::test]
async fn sees_the_write() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;
    let request = request();

    // ANCHOR: read_after
    // Started once, when the application starts
    let balances = bank.subscribe::<Balances>(()).start().await?;

    let token = bank
        .update::<Account>(&id, &request)
        .tracked()
        .execute(&Deposit { amount: 50 })
        .await?;

    // Includes the deposit
    let latest = balances.read_after(token).await?;
    // ANCHOR_END: read_after
    assert_eq!(latest.by_account[&id], 150);

    // ANCHOR: everything
    let token = bank.consistency_token().await?;
    let latest = balances.read_after(token).await?;
    // ANCHOR_END: everything
    assert_eq!(latest.by_account[&id], 150);
    Ok(())
}

// ANCHOR: requests
type Token = ConsistencyToken<u64>;

/// Handles a request to make a deposit. The response includes the token.
async fn deposit(
    bank: &Bank,
    id: &String,
    amount: u64,
    request: &RequestInfo,
) -> Result<Option<Token>, Box<dyn std::error::Error>> {
    let token = bank
        .update::<Account>(id, request)
        .tracked()
        .execute(&Deposit { amount })
        .await?;
    Ok(token)
}

/// Handles a request for a balance. The client sends the token that it got from
/// its last deposit, if there was one.
async fn balance(
    balances: &Running<Balances, u64, inmemory::Error>,
    id: &String,
    token: Option<Token>,
) -> Result<Option<u64>, Box<dyn std::error::Error>> {
    let wait = balances.read_after(token);
    let latest = tokio::time::timeout(Duration::from_secs(1), wait).await??;
    Ok(latest.by_account.get(id).copied())
}
// ANCHOR_END: requests

#[tokio::test]
async fn a_later_request_sees_the_write() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;
    let balances = bank.subscribe::<Balances>(()).start().await?;

    let token = deposit(&bank, &id, 50, &request()).await?;
    // As a client would send it back
    let token = serde_json::from_str(&serde_json::to_string(&token)?)?;
    assert_eq!(balance(&balances, &id, token).await?, Some(150));
    Ok(())
}
