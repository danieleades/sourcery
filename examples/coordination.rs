//! Calling a service for a command, and coordinating two aggregates.
//!
//! A shop looks up the price of an item before it places an order. A reactor
//! then requests a shipment for each order. Orders and shipments are separate
//! aggregates, so no single command changes both.
//!
//! Run with: `cargo run --example coordination`

use std::{convert::Infallible, error::Error, io};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, Create, Created, DomainEvent, EventContext, HandleCreate, React, Reactor,
    Repository, command,
    event::{self, inmemory},
    reactor, snapshot,
};

type Shop = Repository<inmemory::Store<String, ()>>;

#[derive(Debug, Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "order.placed")]
struct OrderPlaced {
    item: String,
    price: u32,
}

#[derive(Debug, Aggregate)]
#[aggregate(id = String, events(OrderPlaced), create(OrderPlaced))]
struct Order {
    price: u32,
}

impl Create<OrderPlaced> for Order {
    fn create(event: &OrderPlaced) -> Self {
        Self { price: event.price }
    }
}

impl Apply<OrderPlaced> for Order {
    fn apply(&mut self, event: &OrderPlaced) {
        self.price = event.price;
    }
}

// ANCHOR: command
struct PlaceOrder {
    item: String,
    price: u32,
}

impl HandleCreate<PlaceOrder> for Order {
    type Error = Infallible;

    fn handle_create(command: &PlaceOrder) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(OrderPlaced {
            item: command.item.clone(),
            price: command.price,
        }))
    }
}

async fn place_order(shop: &Shop, id: &String, item: &str) -> Result<(), Box<dyn Error>> {
    let price = fetch_price(item).await?;
    let command = PlaceOrder {
        item: item.to_string(),
        price,
    };
    shop.create::<Order>(id, &()).execute(&command).await?;
    Ok(())
}
// ANCHOR_END: command

/// Stands in for a request to a pricing service.
async fn fetch_price(item: &str) -> io::Result<u32> {
    tokio::task::yield_now().await;
    match item {
        "teapot" => Ok(25),
        _ => Err(io::Error::other(format!("no price for {item}"))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "shipment.requested")]
struct ShipmentRequested {
    item: String,
}

#[derive(Debug, Aggregate)]
#[aggregate(id = String, events(ShipmentRequested), create(ShipmentRequested))]
struct Shipment {
    item: String,
}

impl Create<ShipmentRequested> for Shipment {
    fn create(event: &ShipmentRequested) -> Self {
        Self {
            item: event.item.clone(),
        }
    }
}

impl Apply<ShipmentRequested> for Shipment {
    fn apply(&mut self, event: &ShipmentRequested) {
        self.item.clone_from(&event.item);
    }
}

struct RequestShipment {
    item: String,
}

impl HandleCreate<RequestShipment> for Shipment {
    type Error = Infallible;

    fn handle_create(command: &RequestShipment) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(ShipmentRequested {
            item: command.item.clone(),
        }))
    }
}

// ANCHOR: reactor
/// Requests a shipment for each order.
struct Shipping {
    shop: Shop,
}

impl Reactor for Shipping {
    type AggregateId = String;
    type Metadata = ();

    const KIND: &'static str = "shipping";

    fn filters<S>(&self) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        reactor::Filters::new().event::<OrderPlaced>()
    }
}

impl React<OrderPlaced> for Shipping {
    async fn react(
        &self,
        ctx: EventContext<'_, String, ()>,
        order: &OrderPlaced,
    ) -> Result<(), reactor::Failure> {
        let command = RequestShipment {
            item: order.item.clone(),
        };
        // The shipment has the same ID as its order, so there can only be one.
        let result = self
            .shop
            .create::<Shipment>(ctx.aggregate_id, &())
            .execute(&command)
            .await;

        match result {
            // Requested now, or the last time this event was delivered.
            Ok(()) | Err(command::CreateError::AlreadyExists) => Ok(()),
            Err(error) => Err(reactor::Failure::retry(error)),
        }
    }
}
// ANCHOR_END: reactor

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let shop: Shop = Repository::new(inmemory::Store::new());

    // ANCHOR: start
    let checkpoints = snapshot::inmemory::Store::new();
    let shipping = shop
        .react(Shipping { shop: shop.clone() })
        .with_checkpoints(checkpoints, snapshot::Policy::Always)
        .start()
        .await?;
    // ANCHOR_END: start

    let id = "order-1".to_string();
    place_order(&shop, &id, "teapot").await?;

    // Only so that the example can print the shipment.
    if let Some(token) = shop.consistency_token().await? {
        shipping.wait_for(token).await?;
    }
    println!("{:?}", shop.load::<Order>(&id).await?);
    println!("{:?}", shop.load::<Shipment>(&id).await?);

    shipping.stop().await?;
    Ok(())
}
