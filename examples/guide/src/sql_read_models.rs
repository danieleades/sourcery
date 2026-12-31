//! Code for `advanced/sql-read-models.md`.

use sourcery::{EventContext, React, Reactor, event::Uuid, reactor, snapshot};
use sqlx::{PgPool, Postgres, Transaction};

use crate::{
    bank::{
        Account, AccountOpened, Deposit, FundsDeposited, FundsWithdrawn, OpenAccount, RequestInfo,
        Withdraw, request,
    },
    postgresql::{connect, database},
};

// ANCHOR: tables
pub async fn create_tables(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS accounts (
             id      TEXT PRIMARY KEY,
             owner   TEXT NOT NULL,
             balance BIGINT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS accounts_handled (
             event_id UUID PRIMARY KEY
         );",
    )
    .execute(pool)
    .await?;
    Ok(())
}
// ANCHOR_END: tables

// ANCHOR: reactor
/// Keeps the `accounts` table up to date.
#[derive(Reactor)]
#[reactor(
    kind = "accounts-table",
    metadata = RequestInfo,
    events(AccountOpened, FundsDeposited, FundsWithdrawn)
)]
pub struct AccountsTable {
    pub pool: PgPool,
}

impl AccountsTable {
    /// Returns `None` if the event was handled before.
    async fn begin(
        &self,
        event_id: Uuid,
    ) -> Result<Option<Transaction<'static, Postgres>>, sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        let added = sqlx::query("INSERT INTO accounts_handled VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(event_id)
            .execute(&mut *transaction)
            .await?;
        Ok((added.rows_affected() == 1).then_some(transaction))
    }

    async fn change_balance(&self, event_id: Uuid, id: &str, by: i64) -> Result<(), sqlx::Error> {
        let Some(mut transaction) = self.begin(event_id).await? else {
            return Ok(());
        };
        sqlx::query("UPDATE accounts SET balance = balance + $2 WHERE id = $1")
            .bind(id)
            .bind(by)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await
    }
}

impl React<FundsDeposited> for AccountsTable {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsDeposited,
    ) -> Result<(), reactor::Failure> {
        // PostgreSQL's integers are signed.
        let amount = i64::try_from(event.amount).map_err(reactor::Failure::fatal)?;
        self.change_balance(ctx.event_id, ctx.aggregate_id, amount)
            .await
            .map_err(reactor::Failure::retry)
    }
}
// ANCHOR_END: reactor

impl AccountsTable {
    async fn open(&self, event_id: Uuid, id: &str, owner: &str) -> Result<(), sqlx::Error> {
        let Some(mut transaction) = self.begin(event_id).await? else {
            return Ok(());
        };
        sqlx::query("INSERT INTO accounts (id, owner, balance) VALUES ($1, $2, 0)")
            .bind(id)
            .bind(owner)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await
    }
}

impl React<AccountOpened> for AccountsTable {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &AccountOpened,
    ) -> Result<(), reactor::Failure> {
        self.open(ctx.event_id, ctx.aggregate_id, &event.owner)
            .await
            .map_err(reactor::Failure::retry)
    }
}

impl React<FundsWithdrawn> for AccountsTable {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &FundsWithdrawn,
    ) -> Result<(), reactor::Failure> {
        let amount = i64::try_from(event.amount).map_err(reactor::Failure::fatal)?;
        self.change_balance(ctx.event_id, ctx.aggregate_id, -amount)
            .await
            .map_err(reactor::Failure::retry)
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn repeated_events_change_nothing() -> Result<(), Box<dyn std::error::Error>> {
    let (_container, url) = database().await?;
    let bank = connect(&url).await?;
    let pool = PgPool::connect(&url).await?;
    create_tables(&pool).await?;
    snapshot::postgres::migrate(&pool).await?;

    let id = "ACC-001".to_string();
    let request = request();
    let owner = "Ada".to_string();
    bank.create::<Account>(&id, &request)
        .execute(&OpenAccount { owner })
        .await?;
    bank.update::<Account>(&id, &request)
        .execute(&Deposit { amount: 100 })
        .await?;

    // `Never` saves no progress, so the second run gets every event again.
    for _ in 0..2 {
        let table = AccountsTable { pool: pool.clone() };
        let progress = snapshot::postgres::Store::new(pool.clone());
        let table = bank
            .react(table)
            .with_checkpoints(progress, snapshot::Policy::Never)
            .start()
            .await?;
        table.caught_up().await?;
        table.stop().await?;
    }
    assert_eq!(balance(&pool, &id).await?, 100);

    let table = AccountsTable { pool: pool.clone() };
    let progress = snapshot::postgres::Store::new(pool.clone());
    // ANCHOR: start
    let table = bank
        .react(table)
        .with_checkpoints(progress, snapshot::Policy::Every(100))
        .start()
        .await?;
    // ANCHOR_END: start
    // ANCHOR: wait
    let token = bank
        .update::<Account>(&id, &request)
        .tracked()
        .execute(&Withdraw { amount: 30 })
        .await?;
    if let Some(token) = token {
        table.wait_for(token).await?;
    }
    // ANCHOR_END: wait
    assert_eq!(balance(&pool, &id).await?, 70);
    Ok(())
}

async fn balance(pool: &PgPool, id: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT balance FROM accounts WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
}
