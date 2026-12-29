//! Shutting down when a reactor fails.
//!
//! A shop emails customers when they place an order. When the mail server
//! rejects the shop's password, the reactor that sends the emails fails. The
//! shop could go on taking orders without anyone noticing that the emails have
//! stopped, so it waits for the reactor as well as for its server.
//!
//! Run with: `cargo run --example reactor_failure`

use std::{convert::Infallible, error::Error, io, time::Duration};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, Create, Created, DomainEvent, EventContext, HandleCreate, React, Reactor,
    Repository,
    event::{self, inmemory},
    reactor,
};

type Shop = Repository<inmemory::Store<String, ()>>;

#[derive(Debug, Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "order.placed")]
struct OrderPlaced {
    number: u32,
}

#[derive(Aggregate)]
#[aggregate(id = String, events(OrderPlaced), create(OrderPlaced))]
struct Order;

impl Create<OrderPlaced> for Order {
    fn create(_event: &OrderPlaced) -> Self {
        Self
    }
}

impl Apply<OrderPlaced> for Order {
    fn apply(&mut self, _event: &OrderPlaced) {}
}

struct PlaceOrder {
    number: u32,
}

impl HandleCreate<PlaceOrder> for Order {
    type Error = Infallible;

    fn handle_create(command: &PlaceOrder) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(OrderPlaced {
            number: command.number,
        }))
    }
}

/// Emails the customer about each order.
struct ConfirmationEmails;

impl Reactor for ConfirmationEmails {
    type AggregateId = String;
    type Metadata = ();

    const KIND: &'static str = "confirmation-emails";

    fn filters<S>(&self) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        reactor::Filters::new().event::<OrderPlaced>()
    }
}

impl React<OrderPlaced> for ConfirmationEmails {
    async fn react(
        &self,
        _ctx: EventContext<'_, String, ()>,
        order: &OrderPlaced,
    ) -> Result<(), reactor::Failure> {
        send_email(order.number)
            .await
            .map_err(reactor::Failure::fatal)
    }
}

/// Stands in for a mail server, where the shop's password expires after two
/// orders.
async fn send_email(order: u32) -> io::Result<()> {
    tokio::time::sleep(Duration::from_millis(10)).await;
    if order > 2 {
        return Err(io::Error::other("the mail server rejected our password"));
    }
    println!("order {order}: emailed");
    Ok(())
}

/// Stands in for a web server that takes an order every 100 milliseconds.
async fn run_server(shop: &Shop) -> Result<(), Box<dyn Error>> {
    for number in 1..=6 {
        println!("order {number}: placed");
        shop.create::<Order>(&number.to_string(), &())
            .execute(&PlaceOrder { number })
            .await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let shop = Repository::new(inmemory::Store::new());
    let emails = shop.react(ConfirmationEmails).start().await?;

    // ANCHOR: stopped
    tokio::select! {
        result = run_server(&shop) => result?,
        () = emails.stopped() => {}
    }
    emails.stop().await?;
    // ANCHOR_END: stopped

    Ok(())
}
