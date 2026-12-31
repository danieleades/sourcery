//! Code for `essentials/reactors.md`.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Create, Created, DomainEvent, EventContext, HandleCreate, React, Reactor, command,
    event::Uuid, reactor, snapshot,
};

use crate::bank::{AccountOpened, Bank, RequestInfo, new_bank, open_account};

/// Stands in for a client of an email service.
#[derive(Clone, Default)]
pub struct Mailer {
    sent: Arc<Mutex<Vec<(Uuid, String)>>>,
}

impl Mailer {
    /// Sends an email, unless there already is one with the same key.
    #[expect(clippy::unused_async, reason = "a real client would need it")]
    pub async fn send(&self, key: Uuid, text: &str) -> io::Result<()> {
        let mut sent = self.sent.lock().expect("no thread panics");
        if sent.iter().all(|(other, _)| *other != key) {
            sent.push((key, text.to_string()));
        }
        drop(sent);
        Ok(())
    }

    /// Every email sent so far.
    pub fn sent(&self) -> Vec<String> {
        let sent = self.sent.lock().expect("no thread panics");
        sent.iter().map(|(_, text)| text.clone()).collect()
    }
}

// ANCHOR: reactor
#[derive(Reactor)]
#[reactor(kind = "welcome-emails", metadata = RequestInfo, events(AccountOpened))]
pub struct WelcomeEmails {
    pub mailer: Mailer,
}

impl React<AccountOpened> for WelcomeEmails {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &AccountOpened,
    ) -> Result<(), reactor::Failure> {
        self.mailer
            .send(ctx.event_id, &format!("Welcome, {}!", event.owner))
            .await
            .map_err(reactor::Failure::retry)
    }
}
// ANCHOR_END: reactor

#[derive(Clone, Debug, Serialize, Deserialize, DomainEvent)]
#[event(kind = "card.issued")]
pub struct CardIssued {
    pub name: String,
}

#[derive(Aggregate)]
#[aggregate(kind = "card", id = String, create(CardIssued))]
pub struct Card {
    pub name: String,
}

impl Create<CardIssued> for Card {
    fn create(event: &CardIssued) -> Self {
        Self {
            name: event.name.clone(),
        }
    }
}

pub struct IssueCard {
    pub name: String,
}

impl HandleCreate<IssueCard> for Card {
    type Error = !;

    fn handle_create(command: &IssueCard) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(CardIssued {
            name: command.name.clone(),
        }))
    }
}

// ANCHOR: coordinate
/// Issues a card for each new account.
#[derive(Reactor)]
#[reactor(kind = "card-issuer", metadata = RequestInfo, events(AccountOpened))]
pub struct CardIssuer {
    pub bank: Bank,
}

impl React<AccountOpened> for CardIssuer {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        event: &AccountOpened,
    ) -> Result<(), reactor::Failure> {
        // ANCHOR: same_request
        let request = RequestInfo {
            user: "card-issuer".to_string(),
            request_id: ctx.metadata.request_id.clone(),
        };
        // ANCHOR_END: same_request
        let command = IssueCard {
            name: event.owner.clone(),
        };

        // The card has the same ID as its account, so there can only be one.
        let result = self
            .bank
            .create::<Card>(ctx.aggregate_id, &request)
            .execute(&command)
            .await;

        match result {
            // Issued now, or the last time that this event was delivered.
            Ok(()) | Err(command::CreateError::AlreadyExists) => Ok(()),
            Err(error) => Err(reactor::Failure::retry(error)),
        }
    }
}
// ANCHOR_END: coordinate

// ANCHOR: instances
#[derive(Reactor)]
#[reactor(kind = "webhook", metadata = RequestInfo, events(AccountOpened))]
pub struct Webhook {
    #[reactor(instance_id)]
    pub url: String,
    pub client: HttpClient,
}
// ANCHOR_END: instances

/// Stands in for an HTTP client.
pub struct HttpClient;

impl HttpClient {
    #[expect(clippy::unused_async, reason = "a real client would need it")]
    pub async fn post(&self, _url: &str, _key: Uuid) -> io::Result<()> {
        Ok(())
    }
}

impl React<AccountOpened> for Webhook {
    async fn react(
        &self,
        ctx: EventContext<'_, String, RequestInfo>,
        _event: &AccountOpened,
    ) -> Result<(), reactor::Failure> {
        self.client
            .post(&self.url, ctx.event_id)
            .await
            .map_err(reactor::Failure::retry)
    }
}

#[tokio::test]
async fn sends_an_email() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let mailer = Mailer::default();
    open_account(&bank).await?;

    let sent = mailer.clone();
    // ANCHOR: start
    let progress = snapshot::inmemory::Store::new();

    let emails = bank
        .react(WelcomeEmails { mailer })
        .with_checkpoints(progress, snapshot::Policy::Always)
        .start()
        .await?;
    // ANCHOR_END: start

    // ANCHOR: caught_up
    tokio::time::timeout(Duration::from_secs(30), emails.caught_up()).await??;
    // ANCHOR_END: caught_up
    assert_eq!(sent.sent(), ["Welcome, Ada!"]);

    emails.stop().await?;
    Ok(())
}

#[tokio::test]
async fn issues_one_card() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    let id = open_account(&bank).await?;

    // Without checkpoints, the second run gets every event again.
    for _ in 0..2 {
        let issuer = CardIssuer { bank: bank.clone() };
        bank.react(issuer).start().await?.caught_up().await?;
    }
    let card = bank.load::<Card>(&id).await?;
    assert_eq!(card.map(|card| card.name), Some("Ada".to_string()));
    Ok(())
}

#[tokio::test]
async fn webhooks_run_side_by_side() -> Result<(), Box<dyn std::error::Error>> {
    let bank = new_bank();
    open_account(&bank).await?;
    for url in ["https://a.example", "https://b.example"] {
        let url = url.to_string();
        let client = HttpClient;
        let webhook = bank.react(Webhook { url, client }).start().await?;
        webhook.caught_up().await?;
    }
    Ok(())
}
