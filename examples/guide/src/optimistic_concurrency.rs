//! Code for `advanced/optimistic-concurrency.md`.

use sourcery::command;

use crate::bank::{Account, Withdraw, new_bank, open_account, request};

#[tokio::test]
async fn retries() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;
    let request = request();

    // ANCHOR: retry
    bank.update::<Account>(&id, &request)
        .retry_conflicts(3)
        .execute(&Withdraw { amount: 30 })
        .await?;
    // ANCHOR_END: retry

    // ANCHOR: errors
    let result = bank
        .update::<Account>(&id, &request)
        .execute(&Withdraw { amount: 500 })
        .await;

    match result {
        Ok(()) => println!("done"),
        Err(command::UpdateError::Rejected(reason)) => println!("refused: {reason}"),
        Err(command::UpdateError::NotFound) => println!("no such account"),
        Err(command::UpdateError::Conflict(_)) => println!("someone else changed it"),
        Err(error) => return Err(error.into()),
    }
    // ANCHOR_END: errors
    Ok(())
}
