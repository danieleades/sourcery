//! Integration tests for repository functionality.

#![cfg(feature = "test-util")]

use std::{
    fmt::Display,
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as JsonValue;
use sourcery::{
    Aggregate, Apply, ApplyProjection, Create, Created, DomainEvent, EventContext, Handle,
    HandleCreate, Projection, Repository, StorageKey,
    command::{self, CommandFor, Update},
    event::{self, NonEmpty, Store as _, inmemory},
    projection,
    snapshot::{self, Snapshot, Store as _, inmemory::Store as InMemorySnapshotStore},
    test::RepositoryExt,
};
use thiserror::Error;
use tokio_stream::{Stream, StreamExt as _};

// ============================================================================
// Test Domain: Counter
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ValueAdded {
    amount: i32,
}

impl sourcery::DomainEvent for ValueAdded {
    const KIND: &'static str = "value-added";
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    kind = "counter",
    id = String,
    events(ValueAdded),
    derives(Debug, PartialEq, Eq)
)]
struct Counter {
    value: i32,
}

impl Apply<ValueAdded> for Counter {
    fn apply(&mut self, event: &ValueAdded) {
        self.value += event.amount;
    }
}

struct AddValue {
    amount: i32,
}

impl Handle<AddValue> for Counter {
    type Error = String;

    fn handle(&self, command: &AddValue) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        if command.amount <= 0 {
            return Err("amount must be positive".to_string());
        }
        Ok(vec![
            ValueAdded {
                amount: command.amount,
            }
            .into(),
        ])
    }
}

impl HandleCreate<AddValue> for Counter {
    type Error = String;

    fn handle_create(command: &AddValue) -> Result<Created<Self>, Self::Error> {
        if command.amount <= 0 {
            return Err("amount must be positive".to_string());
        }
        Ok(Created::new(ValueAdded {
            amount: command.amount,
        }))
    }
}

struct NoOp;

impl Handle<NoOp> for Counter {
    type Error = String;

    fn handle(&self, _: &NoOp) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![])
    }
}

struct RequireAtLeast {
    min: i32,
}

impl Handle<RequireAtLeast> for Counter {
    type Error = String;

    fn handle(&self, command: &RequireAtLeast) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        if self.value < command.min {
            return Err("insufficient value".to_string());
        }
        Ok(vec![])
    }
}

// ============================================================================
// Test Domain: Per-aggregate ID types
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProductId(String);

impl StorageKey<String> for ProductId {
    fn to_key(&self) -> String {
        format!("product:{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrderId(u64);

impl StorageKey<String> for OrderId {
    fn to_key(&self) -> String {
        format!("order:{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProductCreated {
    product_id: String,
    name: String,
}

impl DomainEvent for ProductCreated {
    const KIND: &'static str = "product-created";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ProductRenamed {
    name: String,
}

impl DomainEvent for ProductRenamed {
    const KIND: &'static str = "product-renamed";
}

#[derive(Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    kind = "product",
    id = ProductId,
    create(ProductCreated),
    events(ProductRenamed),
    derives(Debug, PartialEq, Eq)
)]
struct Product {
    id: String,
    name: String,
    rename_count: u32,
}

impl Apply<ProductRenamed> for Product {
    fn apply(&mut self, event: &ProductRenamed) {
        self.name.clone_from(&event.name);
        self.rename_count += 1;
    }
}

impl Create<ProductCreated> for Product {
    fn create(event: &ProductCreated) -> Self {
        Self {
            id: event.product_id.clone(),
            name: event.name.clone(),
            rename_count: 0,
        }
    }
}

struct CreateProduct {
    id: ProductId,
    name: String,
}

impl HandleCreate<CreateProduct> for Product {
    type Error = String;

    fn handle_create(command: &CreateProduct) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(ProductCreated {
            product_id: command.id.0.clone(),
            name: command.name.clone(),
        }))
    }
}

struct RenameProduct {
    name: String,
}

impl Handle<RenameProduct> for Product {
    type Error = String;

    fn handle(&self, command: &RenameProduct) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![
            ProductRenamed {
                name: command.name.clone(),
            }
            .into(),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OrderPlaced {
    order_id: u64,
}

impl DomainEvent for OrderPlaced {
    const KIND: &'static str = "order-placed";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OrderLineAdded {
    sku: String,
    quantity: u32,
}

impl DomainEvent for OrderLineAdded {
    const KIND: &'static str = "order-line-added";
}

#[derive(Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    kind = "order",
    id = OrderId,
    create(OrderPlaced),
    events(OrderLineAdded),
    derives(Debug, PartialEq, Eq)
)]
struct Order {
    id: u64,
    line_count: u32,
    total_quantity: u32,
}

impl Apply<OrderLineAdded> for Order {
    fn apply(&mut self, event: &OrderLineAdded) {
        self.line_count += 1;
        self.total_quantity += event.quantity;
    }
}

impl Create<OrderPlaced> for Order {
    fn create(event: &OrderPlaced) -> Self {
        Self {
            id: event.order_id,
            line_count: 0,
            total_quantity: 0,
        }
    }
}

struct PlaceOrder {
    id: OrderId,
}

impl HandleCreate<PlaceOrder> for Order {
    type Error = String;

    fn handle_create(command: &PlaceOrder) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(OrderPlaced {
            order_id: command.id.0,
        }))
    }
}

struct AddOrderLine {
    sku: String,
    quantity: u32,
}

impl Handle<AddOrderLine> for Order {
    type Error = String;

    fn handle(&self, command: &AddOrderLine) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![
            OrderLineAdded {
                sku: command.sku.clone(),
                quantity: command.quantity,
            }
            .into(),
        ])
    }
}

// ============================================================================
// Custom Snapshot Stores for Testing
// ============================================================================

#[derive(Debug, Error)]
#[error("snapshot load failed")]
struct SnapshotLoadError;

#[derive(Debug)]
struct FailingLoadSnapshotStore;

impl snapshot::Store<String> for FailingLoadSnapshotStore {
    type Error = SnapshotLoadError;
    type Position = u64;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "the explicit Future form would make the Send bound depend on T; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load<T>(
        &self,
        _: &str,
        _: &String,
    ) -> Result<Option<Snapshot<Self::Position, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        Err(SnapshotLoadError)
    }

    fn save<T>(
        &self,
        _: &str,
        _: &String,
        _: Snapshot<Self::Position, T>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Ok(()))
    }
}

#[derive(Debug, Default)]
struct CorruptSnapshotStore;

impl snapshot::Store<String> for CorruptSnapshotStore {
    type Error = SnapshotLoadError;
    type Position = u64;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "the explicit Future form would make the Send bound depend on T; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load<T>(
        &self,
        _: &str,
        _: &String,
    ) -> Result<Option<Snapshot<Self::Position, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        Err(SnapshotLoadError)
    }

    fn save<T>(
        &self,
        _: &str,
        _: &String,
        _: Snapshot<Self::Position, T>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Err(SnapshotLoadError))
    }
}

#[derive(Debug)]
struct TrackingSnapshotStore {
    load_called: AtomicBool,
}

impl TrackingSnapshotStore {
    const fn new() -> Self {
        Self {
            load_called: AtomicBool::new(false),
        }
    }

    fn load_called(&self) -> bool {
        self.load_called.load(Ordering::Relaxed)
    }
}

impl snapshot::Store<String> for TrackingSnapshotStore {
    type Error = !;
    type Position = u64;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "the explicit Future form would make the Send bound depend on T; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load<T>(
        &self,
        _: &str,
        _: &String,
    ) -> Result<Option<Snapshot<Self::Position, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        self.load_called.store(true, Ordering::Relaxed);
        Ok(None)
    }

    fn save<T>(
        &self,
        _: &str,
        _: &String,
        _: Snapshot<Self::Position, T>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Ok(()))
    }
}

// ============================================================================
// Test Domain: CounterTotal projection
// ============================================================================

/// A per-counter read model with snapshot support, used to exercise
/// `load_projection_with_snapshot`.
#[derive(Default, Serialize, Deserialize, Projection)]
#[projection(kind = "counter-total", aggregate = Counter)]
struct CounterTotal {
    total: i32,
}

impl ApplyProjection<CounterEvent> for CounterTotal {
    fn apply_projection(&mut self, _ctx: EventContext<'_, String, ()>, event: &CounterEvent) {
        let CounterEvent::ValueAdded(e) = event;
        self.total += e.amount;
    }
}

// ============================================================================
// Custom store for concurrency retry testing
// ============================================================================

const RIVAL_AMOUNT: i32 = 10;

/// Wraps an in-memory store. Just before the first commit that `sabotages`
/// selects, a rival writer adds [`RIVAL_AMOUNT`] to the same stream.
///
/// This makes a command lose a race every time, without real concurrency.
struct SabotageStore {
    inner: inmemory::Store<String, ()>,
    conflicted: AtomicBool,
    sabotages: fn(Option<u64>) -> bool,
    /// Whether every load fails, after yielding all its events.
    fails_loads: bool,
}

impl SabotageStore {
    fn new(sabotages: fn(Option<u64>) -> bool) -> Self {
        Self {
            inner: inmemory::Store::new(),
            conflicted: AtomicBool::new(false),
            sabotages,
            fails_loads: false,
        }
    }
}

impl event::Store for SabotageStore {
    type Checkpoint = u64;
    type Data = JsonValue;
    type Error = inmemory::Error;
    type Id = String;
    type Metadata = ();
    type Position = u64;

    fn decode_event<E>(
        &self,
        stored: &event::Envelope<String, u64, JsonValue, ()>,
    ) -> Result<E, inmemory::Error>
    where
        E: DomainEvent + DeserializeOwned,
    {
        self.inner.decode_event(stored)
    }

    fn stream_version<'a>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a String,
    ) -> impl Future<Output = Result<Option<u64>, inmemory::Error>> + Send + 'a {
        self.inner.stream_version(aggregate_kind, aggregate_id)
    }

    fn commit_events<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a String,
        events: NonEmpty<E>,
        _metadata: &'a (),
    ) -> impl Future<
        Output = Result<event::Committed<u64, u64>, event::CommitError<inmemory::Error>>,
    > + Send
    + 'a
    where
        E: event::Kind + Serialize + Send + Sync + 'a,
        (): Clone,
    {
        self.inner
            .commit_events(aggregate_kind, aggregate_id, events, &())
    }

    fn commit_events_optimistic<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a String,
        expected_version: Option<u64>,
        events: NonEmpty<E>,
        _metadata: &'a (),
    ) -> impl Future<
        Output = Result<
            event::Committed<u64, u64>,
            event::OptimisticCommitError<u64, inmemory::Error>,
        >,
    > + Send
    + 'a
    where
        E: event::Kind + Serialize + Send + Sync + 'a,
        (): Clone,
    {
        let kind = aggregate_kind.to_string();
        let id = aggregate_id.clone();
        let inner = self.inner.clone();
        let rival_first =
            (self.sabotages)(expected_version) && !self.conflicted.swap(true, Ordering::Relaxed);
        async move {
            if rival_first {
                let rival = NonEmpty::singleton(ValueAdded {
                    amount: RIVAL_AMOUNT,
                });
                inner
                    .commit_events(&kind, &id, rival, &())
                    .await
                    .expect("the rival's commit is unchecked");
            }
            inner
                .commit_events_optimistic(&kind, &id, expected_version, events, &())
                .await
        }
    }

    fn load_events(
        &self,
        filters: &[event::Filter<String, u64>],
    ) -> impl Stream<Item = Result<event::Envelope<String, u64, JsonValue, ()>, inmemory::Error>> + Send
    {
        let failure = self
            .fails_loads
            .then(|| Err(inmemory::Error::Deserialization("connection lost".into())));
        self.inner
            .load_events(filters)
            .chain(tokio_stream::iter(failure))
    }
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn per_aggregate_ids_share_one_string_store() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    let product_id = ProductId("42".to_string());
    let order_id = OrderId(42);

    repo.create::<Product>(&product_id, &())
        .execute(&CreateProduct {
            id: product_id.clone(),
            name: "Widget".to_string(),
        })
        .await
        .unwrap();
    repo.create::<Order>(&order_id, &())
        .execute(&PlaceOrder { id: order_id })
        .await
        .unwrap();

    repo.update::<Product>(&product_id, &())
        .execute(&RenameProduct {
            name: "Widget Pro".to_string(),
        })
        .await
        .unwrap();
    repo.update::<Order>(&order_id, &())
        .execute(&AddOrderLine {
            sku: "42".to_string(),
            quantity: 3,
        })
        .await
        .unwrap();

    let product = repo
        .load::<Product>(&product_id)
        .await
        .unwrap()
        .expect("product exists");
    let order = repo
        .load::<Order>(&order_id)
        .await
        .unwrap()
        .expect("order exists");

    assert_eq!(product.name, "Widget Pro");
    assert_eq!(product.rename_count, 1);
    assert_eq!(order.total_quantity, 3);
    let product_key: String = product_id.to_key();
    let order_key: String = order_id.to_key();
    assert_ne!(product_key, order_key);
    assert!(
        repo.event_store()
            .stream_version(Product::KIND, &product_key)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo.event_store()
            .stream_version(Order::KIND, &order_key)
            .await
            .unwrap()
            .is_some()
    );
}

/// A per-order read model scoped to one `Order` instance. The store is keyed on
/// `String`, but `Order` keys on the `OrderId` newtype — exercising
/// `Filters::events_for::<Order>` with an `&OrderId`, the case the old
/// `A: Aggregate<Id = S::Id>` bound made impossible.
#[derive(Default, Projection)]
#[projection(kind = "order-summary", aggregate = Order)]
struct OrderSummary {
    lines: u32,
    quantity: u32,
}

impl ApplyProjection<OrderEvent> for OrderSummary {
    fn apply_projection(&mut self, _ctx: EventContext<'_, String, ()>, event: &OrderEvent) {
        match event {
            OrderEvent::OrderPlaced(_) => {}
            OrderEvent::OrderLineAdded(line) => {
                self.lines += 1;
                self.quantity += line.quantity;
            }
        }
    }
}

#[tokio::test]
async fn scoped_projection_over_newtype_keyed_aggregate() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    let target = OrderId(1);
    let other = OrderId(2);

    for id in [target, other] {
        repo.create::<Order>(&id, &())
            .execute(&PlaceOrder { id })
            .await
            .unwrap();
    }
    repo.update::<Order>(&target, &())
        .execute(&AddOrderLine {
            sku: "a".to_string(),
            quantity: 3,
        })
        .await
        .unwrap();
    // A line on a *different* order instance that the scoped filter must
    // exclude.
    repo.update::<Order>(&other, &())
        .execute(&AddOrderLine {
            sku: "b".to_string(),
            quantity: 99,
        })
        .await
        .unwrap();

    let summary = repo.load_projection::<OrderSummary>(&target).await.unwrap();

    assert_eq!(summary.lines, 1, "only the target order's line is counted");
    assert_eq!(
        summary.quantity, 3,
        "the other order's quantity is excluded"
    );
}

#[tokio::test]
async fn per_aggregate_ids_share_snapshot_store() {
    let store = inmemory::Store::<String, ()>::new();
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(store).with_snapshots(snapshots, snapshot::Policy::Always);

    let product_id = ProductId("42".to_string());
    let order_id = OrderId(42);

    repo.create::<Product>(&product_id, &())
        .execute(&CreateProduct {
            id: product_id.clone(),
            name: "Widget".to_string(),
        })
        .await
        .unwrap();
    repo.create::<Order>(&order_id, &())
        .execute(&PlaceOrder { id: order_id })
        .await
        .unwrap();
    repo.update::<Product>(&product_id, &())
        .execute(&RenameProduct {
            name: "Widget Pro".to_string(),
        })
        .await
        .unwrap();
    repo.update::<Order>(&order_id, &())
        .execute(&AddOrderLine {
            sku: "42".to_string(),
            quantity: 3,
        })
        .await
        .unwrap();

    let product_key: String = product_id.to_key();
    let order_key: String = order_id.to_key();

    let product_snapshot = repo
        .snapshot_store()
        .load::<Product>(Product::KIND, &product_key)
        .await
        .unwrap()
        .expect("product snapshot exists");
    let order_snapshot = repo
        .snapshot_store()
        .load::<Order>(Order::KIND, &order_key)
        .await
        .unwrap()
        .expect("order snapshot exists");

    assert_eq!(product_snapshot.data.name, "Widget Pro");
    assert_eq!(order_snapshot.data.total_quantity, 3);

    let product = repo
        .load::<Product>(&product_id)
        .await
        .unwrap()
        .expect("product resumes from snapshot");
    let order = repo
        .load::<Order>(&order_id)
        .await
        .unwrap()
        .expect("order resumes from snapshot");

    assert_eq!(product.name, product_snapshot.data.name);
    assert_eq!(order.total_quantity, order_snapshot.data.total_quantity);
}

#[tokio::test]
async fn saves_snapshot_and_exposes_snapshot_store() {
    let store = inmemory::Store::new();
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(store).with_snapshots(snapshots, snapshot::Policy::Always);

    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 5 })
        .await
        .unwrap();

    let loaded = repo
        .snapshot_store()
        .load::<Counter>(Counter::KIND, &id)
        .await
        .unwrap();
    assert!(loaded.is_some());
}

#[tokio::test]
async fn no_events_does_not_persist_or_snapshot() {
    let store = inmemory::Store::new();
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(store).with_snapshots(snapshots, snapshot::Policy::Always);

    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();
    let version = repo.event_store().stream_version(Counter::KIND, &id);
    let version = version.await.unwrap();

    repo.update::<Counter>(&id, &())
        .execute(&NoOp)
        .await
        .unwrap();

    let after = repo.event_store().stream_version(Counter::KIND, &id);
    assert_eq!(after.await.unwrap(), version);
    let snapshot = repo
        .snapshot_store()
        .load::<Counter>(Counter::KIND, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(snapshot.position), version);
}

#[tokio::test]
async fn snapshot_load_failure_falls_back_to_full_replay() {
    let store = inmemory::Store::new();
    let repo =
        Repository::new(store).with_snapshots(FailingLoadSnapshotStore, snapshot::Policy::Always);

    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();

    repo.update::<Counter>(&id, &())
        .execute(&RequireAtLeast { min: 5 })
        .await
        .unwrap();
}

#[tokio::test]
async fn corrupt_snapshot_ignores_error() {
    let store = inmemory::Store::new();
    let repo =
        Repository::new(store).with_snapshots(CorruptSnapshotStore, snapshot::Policy::Always);

    repo.create::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();
}

#[tokio::test]
async fn retry_with_zero_retries_still_attempts_once() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let id = "c1".to_string();

    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();

    repo.update::<Counter>(&id, &())
        .retry_conflicts(0)
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();
}

#[tokio::test]
async fn retry_surfaces_non_concurrency_errors() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let id = "c1".to_string();

    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();

    let err = repo
        .update::<Counter>(&id, &())
        .retry_conflicts(3)
        .execute(&AddValue { amount: 0 })
        .await
        .unwrap_err();

    assert!(matches!(err, command::UpdateError::Rejected(_)));
}

#[tokio::test]
async fn upsert_creates_when_stream_does_not_exist() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let id = "c1".to_string();

    repo.upsert::<Counter>(&id, &())
        .execute(&AddValue { amount: 5 })
        .await
        .unwrap();

    let counter: Counter = repo.load(&id).await.unwrap().expect("counter should exist");
    assert_eq!(counter.value, 5);
}

#[tokio::test]
async fn upsert_updates_when_stream_already_exists() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let id = "c1".to_string();

    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 3 })
        .await
        .unwrap();

    repo.upsert::<Counter>(&id, &())
        .execute(&AddValue { amount: 7 })
        .await
        .unwrap();

    let counter: Counter = repo.load(&id).await.unwrap().expect("counter should exist");
    assert_eq!(counter.value, 10);
}

#[tokio::test]
async fn load_consults_snapshot_store() {
    let store = inmemory::Store::<String, ()>::new();
    let snapshots = TrackingSnapshotStore::new();
    let repo = Repository::new(store).with_snapshots(snapshots, snapshot::Policy::Always);

    // No events have been committed, so load returns None.
    let counter: Option<Counter> = repo.load(&"c1".to_string()).await.unwrap();

    assert!(counter.is_none());
    assert!(repo.snapshot_store().load_called());
}

#[tokio::test]
async fn load_projection_with_snapshot_stores_and_resumes_from_snapshot() {
    let store = inmemory::Store::<String, ()>::new();
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(store);

    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 3 })
        .await
        .unwrap();
    repo.update::<Counter>(&id, &())
        .execute(&AddValue { amount: 7 })
        .await
        .unwrap();

    // First load: no snapshot yet — replays from events and saves a snapshot.
    let total: CounterTotal = repo
        .load_projection_with_snapshot(&id, &snapshots, snapshot::Policy::Always)
        .await
        .unwrap();
    assert_eq!(total.total, 10);

    let snapshot_id = projection::SnapshotId::new::<CounterTotal, inmemory::Store<String, ()>>(&id);
    assert!(
        snapshots
            .load::<CounterTotal>(CounterTotal::KIND, &snapshot_id)
            .await
            .unwrap()
            .is_some(),
        "snapshot must be stored after first projection load"
    );

    // Add a new event after the snapshot was taken.
    repo.update::<Counter>(&id, &())
        .execute(&AddValue { amount: 5 })
        .await
        .unwrap();

    // Second load: resumes from the snapshot and applies only the new event.
    let total2: CounterTotal = repo
        .load_projection_with_snapshot(&id, &snapshots, snapshot::Policy::Always)
        .await
        .unwrap();
    assert_eq!(
        total2.total, 15,
        "snapshot resume must apply only post-snapshot events"
    );
}

#[tokio::test]
async fn retry_conflicts_reruns_an_update() {
    let repo = Repository::new(SabotageStore::new(|expected| expected.is_some()));
    let id = "c1".to_string();

    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();

    // A rival gets in before the first attempt, but not before the second.
    repo.update::<Counter>(&id, &())
        .retry_conflicts(1)
        .execute(&AddValue { amount: 1 })
        .await
        .expect("update must succeed after one retry");

    let counter: Counter = repo.load(&id).await.unwrap().expect("counter must exist");
    assert_eq!(
        counter.value,
        1 + RIVAL_AMOUNT + 1,
        "the create, the rival's event and the retried update are all applied"
    );
}

/// State built from only some of the events would look valid, so it must never
/// be returned or used to handle a command.
#[tokio::test]
async fn an_error_after_some_events_fails_the_whole_load() {
    let mut store = SabotageStore::new(|_| false);
    store.fails_loads = true;
    let repo = Repository::new(store);
    let id = "c1".to_string();
    // Creating doesn't load.
    let add = AddValue { amount: 1 };
    let create = repo.create::<Counter>(&id, &()).execute(&add).await;
    create.unwrap();

    let error = repo.load::<Counter>(&id).await.unwrap_err();
    assert!(matches!(error, projection::Error::Store(_)), "{error}");

    let result = repo.load_projection::<CounterTotal>(&id).await;
    assert!(matches!(result, Err(projection::Error::Store(_))));

    let update = repo.update::<Counter>(&id, &()).execute(&add).await;
    assert!(matches!(update, Err(command::UpdateError::Load(_))));
    let version = repo.event_store().stream_version(Counter::KIND, &id).await;
    assert_eq!(version.unwrap(), Some(0));
}

/// A store where a rival creates the stream just before the first command does.
fn lost_race_to_create() -> Repository<SabotageStore> {
    Repository::new(SabotageStore::new(|expected| expected.is_none()))
}

#[tokio::test]
async fn upsert_that_loses_the_race_to_create_reports_a_conflict() {
    let repo = lost_race_to_create();
    let id = "c1".to_string();

    let error = repo
        .upsert::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap_err();

    let command::UpsertError::Conflict(conflict) = error else {
        panic!("expected a conflict, got {error}");
    };
    let rival_version = repo
        .event_store()
        .stream_version(Counter::KIND, &id)
        .await
        .unwrap();
    assert!(rival_version.is_some());
    assert_eq!(conflict.expected, None);
    assert_eq!(conflict.actual, rival_version);
}

#[tokio::test]
async fn retry_conflicts_reruns_an_upsert_that_lost_the_race_to_create() {
    let repo = lost_race_to_create();
    let id = "c1".to_string();

    // The retry finds the rival's stream. It can only succeed through `Handle`,
    // as creating the stream would conflict again.
    repo.upsert::<Counter>(&id, &())
        .retry_conflicts(1)
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();

    let counter = repo.load::<Counter>(&id).await.unwrap().unwrap();
    assert_eq!(counter.value, RIVAL_AMOUNT + 1);
}

#[tokio::test]
async fn create_that_loses_the_race_reports_that_the_aggregate_exists() {
    let error = lost_race_to_create()
        .create::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap_err();

    assert!(matches!(error, command::CreateError::AlreadyExists));
}

/// `CommandFor` implies the bounds that a command needs, so generic code
/// doesn't repeat them.
async fn run<S, A, C>(repo: &Repository<S>, id: &A::Id, command: &C) -> Result<(), String>
where
    S: event::Store<Metadata = ()>,
    A: Aggregate + Send,
    A::Id: StorageKey<S::Id> + Sync,
    C: CommandFor<A, Update, Error: Display>,
{
    repo.update::<A>(id, &())
        .execute(command)
        .await
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn commands_can_be_run_by_a_generic_helper() {
    let repo = Repository::new(inmemory::Store::new());
    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();

    run::<_, Counter, _>(&repo, &id, &AddValue { amount: 2 })
        .await
        .unwrap();

    let counter = repo.load::<Counter>(&id).await.unwrap().unwrap();
    assert_eq!(counter.value, 3);
}

/// Removes from the counter. Fails differently from [`AddValue`].
struct RemoveValue {
    amount: i32,
}

#[derive(Debug, PartialEq, Eq, Error)]
#[error("cannot remove {requested} from {available}")]
struct InsufficientValue {
    requested: i32,
    available: i32,
}

impl Handle<RemoveValue> for Counter {
    type Error = InsufficientValue;

    fn handle(&self, command: &RemoveValue) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        if command.amount > self.value {
            return Err(InsufficientValue {
                requested: command.amount,
                available: self.value,
            });
        }
        Ok(vec![
            ValueAdded {
                amount: -command.amount,
            }
            .into(),
        ])
    }
}

/// Doubles the counter. Never rejected.
struct DoubleValue;

impl Handle<DoubleValue> for Counter {
    type Error = !;

    fn handle(&self, _: &DoubleValue) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![ValueAdded { amount: self.value }.into()])
    }
}

/// Each command returns its own handler's error, not one shared by the whole
/// aggregate.
#[tokio::test]
async fn callers_get_the_error_of_the_command_they_ran() {
    let repo = Repository::new(inmemory::Store::new());
    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();

    let error = repo
        .update::<Counter>(&id, &())
        .execute(&RemoveValue { amount: 5 })
        .await
        .unwrap_err();
    let command::UpdateError::Rejected(InsufficientValue {
        requested,
        available,
    }) = error
    else {
        panic!("expected a rejection, got {error}");
    };
    assert_eq!((requested, available), (5, 1));

    // There is no `Rejected` arm, because this command can't be rejected.
    match repo.update::<Counter>(&id, &()).execute(&DoubleValue).await {
        Ok(()) => {}
        Err(command::UpdateError::NotFound) => panic!("not found"),
        Err(command::UpdateError::Conflict(error)) => panic!("{error}"),
        Err(command::UpdateError::Load(error)) => panic!("{error}"),
        Err(command::UpdateError::Store(error)) => panic!("{error}"),
    }
    assert_eq!(repo.load::<Counter>(&id).await.unwrap().unwrap().value, 2);
}

/// The futures must be `Send`, as for other commands.
#[tokio::test]
async fn tracked_commands_can_be_spawned() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let add = AddValue { amount: 1 };

    let tokens = tokio::spawn(async move {
        let (a, b) = ("a".to_string(), "b".to_string());
        [
            repo.create::<Counter>(&a, &())
                .tracked()
                .execute(&add)
                .await
                .unwrap(),
            repo.update::<Counter>(&a, &())
                .tracked()
                .execute(&add)
                .await
                .unwrap(),
            repo.upsert::<Counter>(&b, &())
                .tracked()
                .execute(&add)
                .await
                .unwrap(),
        ]
    })
    .await
    .unwrap();

    assert!(tokens.iter().all(Option::is_some));
}

#[tokio::test]
async fn snapshot_store_failure_does_not_fail_a_committed_command() {
    let repo = Repository::new(inmemory::Store::new())
        .with_snapshots(CorruptSnapshotStore, snapshot::Policy::Always);
    let id = "c1".to_string();

    // Both commands commit, so both must report success: an error here would
    // invite a retry that appends the events twice.
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();
    repo.update::<Counter>(&id, &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();

    let counter = repo.load::<Counter>(&id).await.unwrap().unwrap();
    assert_eq!(counter.value, 11);
}

/// The future must be `Send`, so it can be awaited inside `tokio::spawn`.
#[tokio::test]
async fn load_projection_with_snapshot_can_be_spawned() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let snapshots = InMemorySnapshotStore::<u64>::new();

    let projection: CounterTotal = tokio::spawn(async move {
        repo.load_projection_with_snapshot(&"c1".to_string(), &snapshots, snapshot::Policy::Always)
            .await
    })
    .await
    .unwrap()
    .unwrap();

    assert_eq!(projection.total, 0);
}

// ============================================================================
// Creation events
// ============================================================================

#[derive(Aggregate)]
#[aggregate(
    kind = "listing",
    id = String,
    create(ProductCreated),
    events(ProductRenamed),
    derives(Debug)
)]
struct Listing {
    name: String,
}

impl Create<ProductCreated> for Listing {
    fn create(event: &ProductCreated) -> Self {
        Self {
            name: event.name.clone(),
        }
    }
}

impl Apply<ProductRenamed> for Listing {
    fn apply(&mut self, event: &ProductRenamed) {
        self.name.clone_from(&event.name);
    }
}

struct AddAll(i32, Vec<i32>);

impl HandleCreate<AddAll> for Counter {
    type Error = !;

    fn handle_create(command: &AddAll) -> Result<Created<Self>, Self::Error> {
        let mut created =
            Created::new(ValueAdded { amount: command.0 }).and(ValueAdded { amount: 10 });
        created.extend(command.1.iter().map(|&amount| ValueAdded { amount }));
        Ok(created)
    }
}

/// The first event must be applied exactly once, both when saving the snapshot
/// and when replaying the events.
#[tokio::test]
async fn creating_with_several_events_applies_each_once() {
    let store = inmemory::Store::<String, ()>::new();
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(store.clone()).with_snapshots(snapshots, snapshot::Policy::Always);
    let id = "c1".to_string();

    repo.create::<Counter>(&id, &())
        .execute(&AddAll(1, vec![100, 1000]))
        .await
        .unwrap();

    let from_snapshot = repo.load::<Counter>(&id).await.unwrap().unwrap();
    assert_eq!(from_snapshot.value, 1111);
    let replayed = Repository::new(store).load::<Counter>(&id).await;
    assert_eq!(replayed.unwrap().unwrap().value, 1111);
}

#[tokio::test]
async fn loading_a_stream_with_the_wrong_first_event_is_an_error() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "p1".to_string();
    let name = "new".to_string();
    repo.seed_events::<Listing>(&id, vec![ProductRenamed { name }.into()])
        .await
        .unwrap();

    let error = repo.load::<Listing>(&id).await.err().unwrap();

    assert_eq!(
        std::error::Error::source(&error).unwrap().to_string(),
        "unexpected event kind `product-renamed`, expected one of [\"product-created\"]"
    );
}

/// Applying it would lose everything since the first one.
#[tokio::test]
async fn loading_a_stream_with_a_second_creation_event_is_an_error() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "p1".to_string();
    let created = || ProductCreated {
        product_id: id.clone(),
        name: "Widget".to_string(),
    };
    repo.seed_events::<Listing>(&id, vec![created().into(), created().into()])
        .await
        .unwrap();

    let error = repo.load::<Listing>(&id).await.err().unwrap();

    assert_eq!(
        std::error::Error::source(&error).unwrap().to_string(),
        "unexpected event kind `product-created`, expected one of [\"product-renamed\"]"
    );
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DomainEvent)]
#[event(kind = "restocked")]
struct Restocked(u32);

/// A restock can start this stream, or come later.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Aggregate)]
#[aggregate(kind = "stock", id = String, create(Restocked), events(Restocked))]
struct Stock {
    quantity: u32,
    restocks: u32,
}

impl Create<Restocked> for Stock {
    fn create(event: &Restocked) -> Self {
        Self {
            quantity: event.0,
            restocks: 0,
        }
    }
}

impl Apply<Restocked> for Stock {
    fn apply(&mut self, event: &Restocked) {
        self.quantity += event.0;
        self.restocks += 1;
    }
}

impl HandleCreate<Restocked> for Stock {
    type Error = !;

    fn handle_create(command: &Restocked) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(command.clone()))
    }
}

impl Handle<Restocked> for Stock {
    type Error = !;

    fn handle(&self, command: &Restocked) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![command.clone().into()])
    }
}

/// Its position decides which handler an event goes to.
#[tokio::test]
async fn an_event_in_both_lists_creates_first_and_applies_later() {
    let store = inmemory::Store::<String, ()>::new();
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(store.clone()).with_snapshots(snapshots, snapshot::Policy::Always);
    let id = "s1".to_string();
    for quantity in [5, 10] {
        repo.upsert::<Stock>(&id, &())
            .execute(&Restocked(quantity))
            .await
            .unwrap();
    }

    let expected = Some(Stock {
        quantity: 15,
        restocks: 1,
    });
    assert_eq!(repo.load::<Stock>(&id).await.unwrap(), expected);
    let replayed = Repository::new(store).load::<Stock>(&id).await;
    assert_eq!(replayed.unwrap(), expected);
}

#[tokio::test]
async fn seed_events_accepts_the_aggregates_own_id_type() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = ProductId("widget".to_string());
    let created = ProductCreated {
        product_id: "widget".to_string(),
        name: "Widget".to_string(),
    };

    repo.seed_events::<Product>(&id, vec![created.into()])
        .await
        .unwrap();

    let product: Product = repo.load(&id).await.unwrap().expect("product exists");
    assert_eq!(product.name, "Widget");
}

// ============================================================================
// Events the aggregate doesn't list
// ============================================================================

/// An event that `Counter` doesn't list, as if it had been removed.
#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "value-doubled")]
struct ValueDoubled;

type CounterRepository = Repository<inmemory::Store<String, ()>>;

async fn add_unlisted_event<M: Sync>(
    repo: &Repository<inmemory::Store<String, ()>, M>,
    id: &String,
) {
    repo.inject_event(Counter::KIND, id, ValueDoubled, ())
        .await
        .unwrap();
}

fn is_unknown_kind<E: std::error::Error>(error: &projection::Error<E>) -> bool {
    matches!(
        error,
        projection::Error::EventDecode(event::DecodeError::UnexpectedKind { kind, .. }) if kind == ValueDoubled::KIND
    )
}

#[tokio::test]
async fn command_reports_an_unlisted_event_instead_of_a_conflict() {
    let repo: CounterRepository = Repository::new(inmemory::Store::new());
    let id = "c1".to_string();
    repo.seed_events::<Counter>(&id, vec![ValueAdded { amount: 1 }.into()])
        .await
        .unwrap();
    add_unlisted_event(&repo, &id).await;

    let error = repo
        .update::<Counter>(&id, &())
        .retry_conflicts(3)
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap_err();

    assert!(
        matches!(&error, command::UpdateError::Load(error) if is_unknown_kind(error)),
        "{error}"
    );
}

#[tokio::test]
async fn load_reports_an_unlisted_event_followed_by_listed_ones() {
    let repo: CounterRepository = Repository::new(inmemory::Store::new());
    let id = "c1".to_string();
    repo.seed_events::<Counter>(&id, vec![ValueAdded { amount: 1 }.into()])
        .await
        .unwrap();
    add_unlisted_event(&repo, &id).await;
    repo.seed_events::<Counter>(&id, vec![ValueAdded { amount: 2 }.into()])
        .await
        .unwrap();

    let error = repo.load::<Counter>(&id).await.unwrap_err();

    assert!(is_unknown_kind(&error), "{error}");
}

#[tokio::test]
async fn stream_with_only_an_unlisted_event_is_not_treated_as_missing() {
    let repo: CounterRepository = Repository::new(inmemory::Store::new());
    let id = "c1".to_string();
    add_unlisted_event(&repo, &id).await;

    let error = repo.load::<Counter>(&id).await.unwrap_err();
    assert!(is_unknown_kind(&error), "{error}");

    let error = repo
        .upsert::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap_err();
    assert!(
        matches!(&error, command::UpsertError::Load(error) if is_unknown_kind(error)),
        "{error}"
    );
}

#[tokio::test]
async fn unlisted_event_after_a_snapshot_is_reported() {
    let snapshots = InMemorySnapshotStore::<u64>::new();
    let repo = Repository::new(inmemory::Store::<String, ()>::new())
        .with_snapshots(snapshots, snapshot::Policy::Always);
    let id = "c1".to_string();
    repo.create::<Counter>(&id, &())
        .execute(&AddValue { amount: 1 })
        .await
        .unwrap();
    add_unlisted_event(&repo, &id).await;

    let error = repo.load::<Counter>(&id).await.unwrap_err();

    assert!(is_unknown_kind(&error), "{error}");
}
