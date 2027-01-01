//! Integration tests for subscription functionality.

#![cfg(feature = "test-util")]

use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, ApplyProjection, Created, DomainEvent, EventContext, Handle, HandleCreate,
    Projection, Repository, command,
    event::{NonEmpty, Store as _, inmemory},
    projection,
    snapshot::{self, Store as _},
    subscription,
};
use tokio_stream::StreamExt;

// ============================================================================
// Test Domain
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ItemAdded {
    name: String,
}

impl DomainEvent for ItemAdded {
    const KIND: &'static str = "item-added";
}

#[derive(Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    kind = "inventory",
    id = String,
    events(ItemAdded),
    derives(Debug, PartialEq, Eq)
)]
struct Inventory {
    count: u32,
}

impl Apply<ItemAdded> for Inventory {
    fn apply(&mut self, _event: &ItemAdded) {
        self.count += 1;
    }
}

struct AddItem {
    name: String,
}

impl Handle<AddItem> for Inventory {
    type Error = String;

    fn handle(&self, command: &AddItem) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(vec![
            ItemAdded {
                name: command.name.clone(),
            }
            .into(),
        ])
    }
}

impl HandleCreate<AddItem> for Inventory {
    type Error = String;

    fn handle_create(command: &AddItem) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(ItemAdded {
            name: command.name.clone(),
        }))
    }
}

/// A command that intentionally produces no events.
struct AddNothing;

impl Handle<AddNothing> for Inventory {
    type Error = String;

    fn handle(&self, _command: &AddNothing) -> Result<Vec<Self::UpdateEvent>, Self::Error> {
        Ok(Vec::new())
    }
}

// ============================================================================
// Test Projection
// ============================================================================

#[derive(Debug, Default, Clone, Serialize, Deserialize, Projection)]
#[projection(kind = "item-count", events(ItemAdded))]
struct ItemCount {
    count: u32,
}

impl ApplyProjection<ItemAdded> for ItemCount {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        _event: &ItemAdded,
    ) {
        self.count += 1;
    }
}

// ============================================================================
// Helper
// ============================================================================

async fn add_item(repo: &Repository<inmemory::Store<String, ()>>, id: &str, name: &str) {
    let command = AddItem {
        name: name.to_string(),
    };
    let id = id.to_string();

    match repo.create::<Inventory>(&id, &()).execute(&command).await {
        Ok(()) => {}
        Err(command::CreateError::AlreadyExists) => {
            repo.update::<Inventory>(&id, &())
                .execute(&command)
                .await
                .unwrap();
        }
        Err(err) => panic!("failed to append command: {err}"),
    }
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn subscription_folds_historical_events_into_snapshot() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "banana").await;

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    // Catch-up completes before `start()` returns, so the historical events are
    // reflected in the snapshot rather than replayed through the stream.
    let (snapshot, _stream) = subscription.updates();
    assert_eq!(snapshot.count, 2);

    subscription.stop().await.unwrap();
}

#[tokio::test]
async fn subscription_receives_live_events() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    // Subscribe before writing so live deltas are delivered to the stream.
    let (snapshot, mut updates) = subscription.updates();
    assert_eq!(snapshot.count, 0);

    add_item(&repo, "inv1", "cherry").await;
    assert_eq!(updates.next().await.unwrap().count, 1);

    add_item(&repo, "inv1", "date").await;
    assert_eq!(updates.next().await.unwrap().count, 2);

    subscription.stop().await.unwrap();
}

#[tokio::test]
async fn subscription_catches_up_then_receives_live() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    add_item(&repo, "inv1", "historical").await;

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    // The historical event is in the snapshot; the stream carries only what
    // follows the subscribe point.
    let (snapshot, mut updates) = subscription.updates();
    assert_eq!(snapshot.count, 1);

    add_item(&repo, "inv1", "live").await;
    assert_eq!(updates.next().await.unwrap().count, 2);

    subscription.stop().await.unwrap();
}

#[tokio::test]
async fn subscription_stop_shuts_down_cleanly() {
    let store: inmemory::Store<String, ()> = inmemory::Store::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    assert!(subscription.is_running());
    subscription.stop().await.unwrap();
}

#[tokio::test]
async fn subscription_start_returns_when_no_events() {
    let store: inmemory::Store<String, ()> = inmemory::Store::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();
    assert!(subscription.is_running());

    subscription.stop().await.unwrap();
}

#[tokio::test]
async fn subscription_with_snapshot_resumes() {
    use sourcery::snapshot::inmemory::Store as SnapshotStore;

    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    add_item(&repo, "inv1", "a").await;
    add_item(&repo, "inv1", "b").await;

    // SnapshotStore keyed by () (InstanceId of ItemCount)
    let snapshots = SnapshotStore::<u64>::new();

    // First subscription: catches up and creates a snapshot on stop
    let sub1 = repo
        .subscribe::<ItemCount>(())
        .with_snapshots(snapshots.clone(), snapshot::Policy::Always)
        .start()
        .await
        .unwrap();

    assert_eq!(sub1.current().count, 2);
    sub1.stop().await.unwrap();

    // Add more events
    add_item(&repo, "inv1", "c").await;

    // Second subscription: should resume from snapshot
    let sub2 = repo
        .subscribe::<ItemCount>(())
        .with_snapshots(snapshots, snapshot::Policy::Always)
        .start()
        .await
        .unwrap();

    // Should resume at the snapshot baseline and fold the new event into the
    // caught-up state.
    assert_eq!(sub2.current().count, 3);

    sub2.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_a_subscription_saves_a_snapshot_unless_the_policy_is_never() {
    for (policy, saves) in [
        (snapshot::Policy::Every(10), true),
        (snapshot::Policy::Never, false),
    ] {
        let repo = Repository::new(inmemory::Store::new());
        let snapshots = snapshot::inmemory::Store::<u64>::new();
        let start = || {
            repo.subscribe::<ItemCount>(())
                .with_snapshots(snapshots.clone(), policy)
                .start()
        };
        for name in ["a", "b", "c"] {
            add_item(&repo, "inv1", name).await;
        }

        let subscription = start().await.unwrap();
        let id = projection::SnapshotId::new::<ItemCount, inmemory::Store<String, ()>>(&());
        let saved = async || {
            snapshots
                .load::<ItemCount>(ItemCount::KIND, &id)
                .await
                .unwrap()
                .map(|snapshot| (snapshot.position, snapshot.data.count))
        };
        assert_eq!(saved().await, None);

        subscription.stop().await.unwrap();
        assert_eq!(saved().await, saves.then_some((2, 3)), "{policy:?}");

        // Nothing is counted twice after a restart.
        let subscription = start().await.unwrap();
        assert_eq!(subscription.current().count, 3);
        subscription.stop().await.unwrap();
    }
}

// ============================================================================
// Read-your-writes: consistency tokens + subscription::Running::wait_for
// ============================================================================
//
// A separate aggregate whose event `ItemCount` does NOT subscribe to. Writes
// here advance the global log without producing any event the projection's
// filter matches — the case that would stall a naive `wait_for` and which the
// frontier mechanism must handle.

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct NoteRecorded {
    text: String,
}

impl DomainEvent for NoteRecorded {
    const KIND: &'static str = "note-recorded";
}

#[derive(Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    kind = "notebook",
    id = String,
    events(NoteRecorded),
    derives(Debug, PartialEq, Eq)
)]
struct Notebook {
    notes: u32,
}

impl Apply<NoteRecorded> for Notebook {
    fn apply(&mut self, _event: &NoteRecorded) {
        self.notes += 1;
    }
}

#[derive(Debug)]
struct RecordNote {
    text: String,
}

impl HandleCreate<RecordNote> for Notebook {
    type Error = String;

    fn handle_create(command: &RecordNote) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(NoteRecorded {
            text: command.text.clone(),
        }))
    }
}

async fn record_note(repo: &Repository<inmemory::Store<String, ()>>, id: &str, text: &str) {
    let id = id.to_string();
    let command = RecordNote {
        text: text.to_string(),
    };
    repo.create::<Notebook>(&id, &())
        .execute(&command)
        .await
        .expect("record note");
}

/// After a matching write, the token resolves once the subscription has applied
/// it — and the projection then reflects the write.
#[tokio::test]
async fn wait_for_resolves_after_matching_write() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    add_item(&repo, "inv1", "apple").await;
    let token = repo
        .consistency_token()
        .await
        .unwrap()
        .expect("token after write");

    // Bounded so a regression surfaces as a failure rather than a hang.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        subscription.wait_for(token),
    )
    .await
    .expect("wait_for must not hang")
    .expect("subscription reached token");

    assert_eq!(
        subscription.processed(),
        Some(0),
        "global progress reflects the single committed event"
    );

    subscription.stop().await.unwrap();
}

/// The crux: a token from a write the projection FILTERS OUT must still resolve
/// (via the global frontier), not stall. Without frontiers the subscription's
/// cursor would never reach the note's checkpoint and this would hang.
#[tokio::test]
async fn wait_for_resolves_for_filtered_out_write() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    // Write only an event `ItemCount` does not subscribe to.
    record_note(&repo, "note1", "hello").await;
    let token = repo
        .consistency_token()
        .await
        .unwrap()
        .expect("token after write");

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        subscription.wait_for(token),
    )
    .await
    .expect("wait_for must resolve via frontier, not hang")
    .expect("subscription reached token");

    subscription.stop().await.unwrap();
}

/// A token captured before a subscription exists still resolves once a later
/// subscription catches up past it.
#[tokio::test]
async fn wait_for_resolves_against_historical_token() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "banana").await;
    let token = repo
        .consistency_token()
        .await
        .unwrap()
        .expect("token after writes");

    // Subscription starts fresh and must catch up through the token.
    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        subscription.wait_for(token),
    )
    .await
    .expect("wait_for must not hang")
    .expect("subscription caught up to token");

    subscription.stop().await.unwrap();
}

/// An empty store has nothing to wait for.
#[tokio::test]
async fn consistency_token_is_none_when_empty() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);
    assert!(repo.consistency_token().await.unwrap().is_none());
}

/// The one-shot `tracked` commands return a token bound to the
/// write; awaiting it resolves and the projection reflects the write.
#[tokio::test]
async fn tracked_write_returns_resolvable_token() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    let token = repo
        .create::<Inventory>(&"inv1".to_string(), &())
        .tracked()
        .execute(&AddItem {
            name: "apple".to_string(),
        })
        .await
        .expect("tracked create")
        .expect("token for committed write");

    // The token names exactly this write: position 0 (first, gap-free).
    assert_eq!(*token.checkpoint(), 0);

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        subscription.wait_for(token),
    )
    .await
    .expect("wait_for must not hang")
    .expect("subscription reached token");

    assert_eq!(subscription.processed(), Some(0));

    subscription.stop().await.unwrap();
}

/// `read_after()` awaits a write token and returns the current projection
/// without draining the update stream.
#[tokio::test]
async fn read_after_reflects_write_without_draining_stream() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    let subscription = repo.subscribe::<ItemCount>(()).start().await.unwrap();

    // Before any write, current() is the initial projection.
    assert_eq!(subscription.current().count, 0);

    for name in ["apple", "banana", "cherry"] {
        let token = repo
            .upsert::<Inventory>(&"inv1".to_string(), &())
            .tracked()
            .execute(&AddItem {
                name: name.to_string(),
            })
            .await
            .expect("tracked upsert")
            .expect("token");

        let projection = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            subscription.read_after(Some(token)),
        )
        .await
        .expect("read_after must not hang")
        .expect("subscription read after token");

        assert!(projection.count > 0);
    }

    // No `next()` draining anywhere — read_after/current sees all three writes.
    assert_eq!(subscription.current().count, 3);
    assert_eq!(subscription.read_after(None).await.unwrap().count, 3);

    subscription.stop().await.unwrap();
}

/// A command that produces no events yields no token.
#[tokio::test]
async fn tracked_write_without_events_returns_none() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store);

    add_item(&repo, "inv1", "apple").await;

    // `AddNothing` handles to an empty event vec on the existing stream.
    let token = repo
        .update::<Inventory>(&"inv1".to_string(), &())
        .tracked()
        .execute(&AddNothing)
        .await
        .expect("tracked update");

    assert!(token.is_none(), "no events committed, so no token");
}

/// Serialises under `ItemAdded`'s kind but cannot be decoded as one.
#[derive(Serialize)]
struct MalformedItem {}

impl DomainEvent for MalformedItem {
    const KIND: &'static str = ItemAdded::KIND;
}

#[tokio::test]
async fn updates_stream_ends_when_subscription_fails() {
    let store = inmemory::Store::<String, ()>::new();
    let subscription = Repository::new(store.clone())
        .subscribe::<ItemCount>(())
        .start()
        .await
        .unwrap();
    let (_, mut updates) = subscription.updates();

    store
        .commit_events(
            Inventory::KIND,
            &"inv".to_string(),
            NonEmpty::singleton(MalformedItem {}),
            &(),
        )
        .await
        .unwrap();

    let next = tokio::time::timeout(std::time::Duration::from_secs(5), updates.next())
        .await
        .expect("stream must end rather than hang");
    assert!(next.is_none());

    tokio::time::timeout(std::time::Duration::from_secs(5), subscription.stopped())
        .await
        .expect("stopped must resolve once the subscription has failed");

    // Subscribing after the failure ends immediately too.
    assert!(subscription.updates().1.next().await.is_none());
    assert!(matches!(
        subscription.stop().await,
        Err(subscription::Error::EventDecode(_))
    ));
}

#[tokio::test]
async fn start_returns_the_error_that_stopped_catch_up() {
    let store = inmemory::Store::<String, ()>::new();
    store
        .commit_events(
            Inventory::KIND,
            &"inv".to_string(),
            NonEmpty::singleton(MalformedItem {}),
            &(),
        )
        .await
        .unwrap();

    let result = Repository::new(store)
        .subscribe::<ItemCount>(())
        .start()
        .await;

    assert!(matches!(result, Err(subscription::Error::EventDecode(_))));
}

/// Isn't one of the events that `Inventory` lists.
#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "item-removed")]
struct ItemRemoved {}

/// Handles `ItemRemoved` twice, and the second handler can't decode it.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StockLevel {
    added: u32,
    removed: u32,
}

impl Projection for StockLevel {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "stock-level";

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        projection::Filters::new()
            .event::<ItemRemoved>()
            .events_for::<Inventory>(&"inv1".to_string())
    }
}

impl ApplyProjection<ItemRemoved> for StockLevel {
    fn apply_projection(&mut self, _ctx: EventContext<'_, String, ()>, _event: &ItemRemoved) {
        self.removed += 1;
    }
}

impl ApplyProjection<InventoryEvent> for StockLevel {
    fn apply_projection(&mut self, _ctx: EventContext<'_, String, ()>, _event: &InventoryEvent) {
        self.added += 1;
    }
}

#[tokio::test]
async fn a_subscription_does_not_save_a_partly_applied_event() {
    let store = inmemory::Store::<String, ()>::new();
    let repo = Repository::new(store.clone());
    add_item(&repo, "inv1", "a").await;
    add_item(&repo, "inv1", "b").await;
    store
        .commit_events(
            Inventory::KIND,
            &"inv1".to_string(),
            NonEmpty::singleton(ItemRemoved {}),
            &(),
        )
        .await
        .unwrap();
    let snapshots = snapshot::inmemory::Store::<u64>::new();

    let result = repo
        .subscribe::<StockLevel>(())
        .with_snapshots(snapshots.clone(), snapshot::Policy::Every(100))
        .start()
        .await;
    assert!(matches!(result, Err(subscription::Error::EventDecode(_))));

    let id = projection::SnapshotId::new::<StockLevel, inmemory::Store<String, ()>>(&());
    let saved = snapshots
        .load::<StockLevel>(StockLevel::KIND, &id)
        .await
        .unwrap();
    assert_eq!(saved.map(|saved| saved.data), None);
}

/// Without snapshots, a projection can hold things that can't be serialised.
#[derive(Clone, Default, Projection)]
#[projection(kind = "shared-count", events(ItemAdded))]
struct SharedCount(Arc<AtomicU32>);

impl ApplyProjection<ItemAdded> for SharedCount {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        _event: &ItemAdded,
    ) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test]
async fn subscribing_without_snapshots_does_not_need_serde() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv", "sword").await;

    let subscription = repo.subscribe::<SharedCount>(()).start().await.unwrap();

    assert_eq!(subscription.current().0.load(Ordering::Relaxed), 1);
}

/// Its instance ID shows whether the background task is still running.
#[derive(Clone)]
struct Tracked;

impl Projection for Tracked {
    type AggregateId = String;
    type InstanceId = Arc<()>;
    type Metadata = ();

    const KIND: &'static str = "tracked";

    fn init(_: &Arc<()>) -> Self {
        Self
    }

    fn filters<S>(_: &Arc<()>) -> projection::Filters<S, Self>
    where
        S: sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        projection::Filters::new().event::<ItemAdded>()
    }
}

impl ApplyProjection<ItemAdded> for Tracked {
    fn apply_projection(&mut self, _ctx: EventContext<'_, String, ()>, _event: &ItemAdded) {}
}

#[tokio::test]
async fn cancelling_start_stops_the_background_task() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv", "sword").await;
    let running = Arc::new(());

    // This polls it once, which starts the task and then waits for it.
    tokio::select! {
        biased;
        _ = repo.subscribe::<Tracked>(Arc::clone(&running)).start() => {
            panic!("it must still be catching up");
        }
        () = std::future::ready(()) => {}
    }
    assert_eq!(Arc::strong_count(&running), 2, "the task must have started");

    let stopped = async {
        while Arc::strong_count(&running) > 1 {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), stopped)
        .await
        .expect("the task is still running");
}
