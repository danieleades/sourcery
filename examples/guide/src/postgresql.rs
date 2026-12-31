//! Code for `essentials/postgresql.md`.

use sourcery::{Repository, event, snapshot};
use sqlx::PgPool;
use testcontainers::{ContainerAsync, ImageExt as _, runners::AsyncRunner as _};
use testcontainers_modules::postgres::Postgres;

use crate::{
    bank::{Account, OpenAccount, RequestInfo, request},
    reactors::{Mailer, WelcomeEmails},
};

// ANCHOR: connect
pub type Bank = Repository<event::postgres::Store<String, RequestInfo>>;

pub async fn connect(url: &str) -> Result<Bank, sqlx::Error> {
    let pool = PgPool::connect(url).await?;

    let events = event::postgres::Store::new(pool);
    events.migrate().await?;

    Ok(Repository::new(events))
}
// ANCHOR_END: connect

/// Starts a reactor that saves its progress in the database.
pub async fn start(
    bank: &Bank,
    pool: PgPool,
    mailer: Mailer,
) -> Result<(), Box<dyn std::error::Error>> {
    // ANCHOR: progress
    snapshot::postgres::migrate(&pool).await?;
    let progress = snapshot::postgres::Store::new(pool);

    let emails = bank
        .react(WelcomeEmails { mailer })
        .with_checkpoints(progress, snapshot::Policy::Always)
        .start()
        .await?;
    // ANCHOR_END: progress
    emails.caught_up().await?;
    emails.stop().await?;
    Ok(())
}

/// Starts a database. It stops when the first value is dropped.
pub async fn database() -> Result<(ContainerAsync<Postgres>, String), Box<dyn std::error::Error>> {
    let container = Postgres::default().with_tag("17").start().await?;
    let host = container.get_host().await?;
    let port = container.get_host_port_ipv4(5432).await?;
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    Ok((container, url))
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn progress_is_kept() -> Result<(), Box<dyn std::error::Error>> {
    let (_container, url) = database().await?;
    let bank = connect(&url).await?;
    let pool = PgPool::connect(&url).await?;
    let owner = "Ada".to_string();
    bank.create::<Account>(&"ACC-001".to_string(), &request())
        .execute(&OpenAccount { owner })
        .await?;

    let mailer = Mailer::default();
    start(&bank, pool.clone(), mailer.clone()).await?;
    assert_eq!(mailer.sent(), ["Welcome, Ada!"]);

    // The second time, the event has been handled.
    let mailer = Mailer::default();
    start(&bank, pool, mailer.clone()).await?;
    assert_eq!(mailer.sent(), Vec::<String>::new());
    Ok(())
}
