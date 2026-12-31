//! Code for `essentials/testing.md`.

// ANCHOR: aggregate
use sourcery::{Created, test};

use crate::bank::{
    Account, AccountOpened, FundsDeposited, FundsWithdrawn, InsufficientFunds, Withdraw,
};

fn account_with(amount: u64) -> Created<Account> {
    let owner = "Ada".to_string();
    Created::new(AccountOpened { owner }).and(FundsDeposited { amount })
}

#[test]
fn withdraws() {
    test::Framework::given(account_with(100))
        .when(&Withdraw { amount: 30 })
        .then_expect_events(&[FundsWithdrawn { amount: 30 }.into()]);
}

#[test]
fn rejects_an_overdraft() {
    test::Framework::given(account_with(100))
        .when(&Withdraw { amount: 150 })
        .then_expect_error_eq(&InsufficientFunds { balance: 100 });
}
// ANCHOR_END: aggregate
use crate::bank::OpenAccount;

// ANCHOR: create
#[test]
fn opens_an_account() {
    let owner = "Ada".to_string();
    test::Framework::<Account>::new()
        .when_create(&OpenAccount {
            owner: owner.clone(),
        })
        .then_expect_events(&[AccountOpened { owner }.into()]);
}
// ANCHOR_END: create

// ANCHOR: projection
use sourcery::test::RepositoryExt as _;

use crate::{bank::new_bank, projections::Balances};

#[tokio::test]
async fn adds_up_deposits() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = "ACC-001".to_string();
    let events = vec![
        FundsDeposited { amount: 100 }.into(),
        FundsDeposited { amount: 25 }.into(),
    ];
    bank.seed_events::<Account>(&id, events).await?;

    let balances = bank.load_projection::<Balances>(&()).await?;

    assert_eq!(balances.by_account[&id], 125);
    Ok(())
}
// ANCHOR_END: projection

// ANCHOR: reactor
use crate::reactors::{Mailer, WelcomeEmails};

#[tokio::test]
async fn welcomes_new_customers() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let owner = "Ada".to_string();
    bank.seed_events::<Account>(&"ACC-001".to_string(), vec![AccountOpened { owner }.into()])
        .await?;

    let mailer = Mailer::default();
    let emails = bank
        .react(WelcomeEmails {
            mailer: mailer.clone(),
        })
        .start()
        .await?;
    emails.caught_up().await?;

    assert_eq!(mailer.sent(), ["Welcome, Ada!"]);
    Ok(())
}
// ANCHOR_END: reactor
