//! Integration tests for projection functionality.

#![cfg(feature = "test-util")]

use std::{collections::HashMap, time::Duration};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, ApplyProjection, Create, Created, DomainEvent, EventContext, Handle,
    HandleCreate, Projection, Repository,
    event::{self, inmemory},
    projection, snapshot, subscription,
    test::RepositoryExt,
};

// ============================================================================
// Test Domain: Counter with Projections
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ValueAdded {
    amount: i32,
}

impl DomainEvent for ValueAdded {
    const KIND: &'static str = "value-added";
}

/// Test helper that serialises to invalid JSON for testing deserialisation
/// error handling. Uses the same KIND as `ValueAdded` but serialises to a
/// string instead of an object.
struct InvalidValueAdded;

impl event::Kind for InvalidValueAdded {
    fn kind(&self) -> &'static str {
        ValueAdded::KIND
    }
}

impl serde::Serialize for InvalidValueAdded {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str("not-an-object")
    }
}

#[derive(Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    id = String,
    events(ValueAdded),
    create(ValueAdded),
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

impl Create<ValueAdded> for Counter {
    fn create(event: &ValueAdded) -> Self {
        let mut this = Self::default();
        <Self as Apply<ValueAdded>>::apply(&mut this, event);
        this
    }
}

struct AddValue {
    amount: i32,
}

impl Handle<AddValue> for Counter {
    type Error = String;

    fn handle(&self, command: &AddValue) -> Result<Vec<Self::Event>, Self::Error> {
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

// ============================================================================
// Test Projection
// ============================================================================

#[derive(Debug, Default, Projection)]
#[projection(events(ValueAdded))]
struct TotalsProjection {
    totals: HashMap<String, i32>,
}

impl ApplyProjection<ValueAdded> for TotalsProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ValueAdded,
    ) {
        *self.totals.entry(ctx.aggregate_id.clone()).or_insert(0) += event.amount;
    }
}

// ============================================================================
// Filtered projection for event_for tests
// ============================================================================

#[derive(Debug, Default, Projection)]
#[projection(aggregate = Counter, events(ValueAdded))]
struct FilteredTotalsProjection {
    totals: HashMap<String, i32>,
}

impl ApplyProjection<ValueAdded> for FilteredTotalsProjection {
    fn apply_projection(
        &mut self,
        ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ValueAdded,
    ) {
        *self.totals.entry(ctx.aggregate_id.clone()).or_insert(0) += event.amount;
    }
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn event_for_filters_by_aggregate() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    repo.create::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();
    repo.create::<Counter>(&"c2".to_string(), &())
        .execute(&AddValue { amount: 20 })
        .await
        .unwrap();

    let projection: FilteredTotalsProjection =
        repo.load_projection(&"c1".to_string()).await.unwrap();

    assert_eq!(projection.totals.get("c1"), Some(&10));
    assert!(!projection.totals.contains_key("c2"));
}

#[tokio::test]
async fn load_surfaces_deserialization_error() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    // Inject malformed JSON data that won't deserialize to ValueAdded
    repo.inject_event(Counter::KIND, &"c1".to_string(), InvalidValueAdded, ())
        .await
        .unwrap();

    let err = repo
        .load_projection::<TotalsProjection>(&())
        .await
        .unwrap_err();

    // Should get EventDecode error with Store variant inside
    match err {
        projection::Error::EventDecode(_) => {
            // Test passes - we got the expected error variant
        }
        other @ projection::Error::Store(_) => panic!("unexpected error: {other:?}"),
    }
}

// ============================================================================
// Tests for events() method with aggregate event enums
//
// The `events()` and `events_for()` builder methods load all events from an
// aggregate's event enum in a single call. This requires implementing
// `ApplyProjection` for the enum type, which dispatches to individual handlers.
//
// This API is useful when:
// - An aggregate replays its own history
// - A projection is tightly coupled to one aggregate and wants all its events
//
// For most projections, prefer chaining `.event::<E>()` calls instead - this
// targets specific event types without needing the enum dispatch impl.
// ============================================================================

/// Second event type to test multi-event aggregate enums
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ValueReset {
    new_value: i32,
}

impl DomainEvent for ValueReset {
    const KIND: &'static str = "value-reset";
}

#[derive(Default, Clone, Serialize, Deserialize, Aggregate)]
#[aggregate(
    id = String,
    events(ValueAdded, ValueReset),
    create(ValueAdded, ValueReset),
    derives(Debug, PartialEq, Eq)
)]
struct MultiEventCounter {
    value: i32,
}

impl Apply<ValueAdded> for MultiEventCounter {
    fn apply(&mut self, event: &ValueAdded) {
        self.value += event.amount;
    }
}

impl Apply<ValueReset> for MultiEventCounter {
    fn apply(&mut self, event: &ValueReset) {
        self.value = event.new_value;
    }
}

impl Create<ValueAdded> for MultiEventCounter {
    fn create(event: &ValueAdded) -> Self {
        Self {
            value: event.amount,
        }
    }
}

impl Create<ValueReset> for MultiEventCounter {
    fn create(event: &ValueReset) -> Self {
        Self {
            value: event.new_value,
        }
    }
}

struct ResetValue {
    new_value: i32,
}

impl Handle<AddValue> for MultiEventCounter {
    type Error = String;

    fn handle(&self, command: &AddValue) -> Result<Vec<Self::Event>, Self::Error> {
        Ok(vec![
            ValueAdded {
                amount: command.amount,
            }
            .into(),
        ])
    }
}

impl HandleCreate<AddValue> for MultiEventCounter {
    type Error = String;

    fn handle_create(command: &AddValue) -> Result<Created<Self>, Self::Error> {
        Ok(Created::new(ValueAdded {
            amount: command.amount,
        }))
    }
}

impl Handle<ResetValue> for MultiEventCounter {
    type Error = String;

    fn handle(&self, command: &ResetValue) -> Result<Vec<Self::Event>, Self::Error> {
        Ok(vec![
            ValueReset {
                new_value: command.new_value,
            }
            .into(),
        ])
    }
}

/// Projection using `events()` to load via the aggregate's event enum
#[derive(Debug, Default)]
struct EnumProjection {
    additions: i32,
    resets: i32,
    last_value: Option<i32>,
}

impl Projection for EnumProjection {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "enum-projection";

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        projection::Filters::new().events::<MultiEventCounterEvent>()
    }
}

impl ApplyProjection<MultiEventCounterEvent> for EnumProjection {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &MultiEventCounterEvent,
    ) {
        match event {
            MultiEventCounterEvent::ValueAdded(e) => {
                self.additions += e.amount;
            }
            MultiEventCounterEvent::ValueReset(e) => {
                self.resets += 1;
                self.last_value = Some(e.new_value);
            }
        }
    }
}

/// Projection using `events_for()` to load from a specific aggregate instance
#[derive(Clone, Debug, Default, Projection)]
#[projection(aggregate = MultiEventCounter)]
struct EventsForProjection {
    additions: i32,
    resets: i32,
    last_value: Option<i32>,
}

impl ApplyProjection<MultiEventCounterEvent> for EventsForProjection {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &MultiEventCounterEvent,
    ) {
        match event {
            MultiEventCounterEvent::ValueAdded(e) => {
                self.additions += e.amount;
            }
            MultiEventCounterEvent::ValueReset(e) => {
                self.resets += 1;
                self.last_value = Some(e.new_value);
            }
        }
    }
}

#[tokio::test]
async fn events_loads_all_events_from_aggregate_enum() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    // Execute commands that produce different event types
    repo.create::<MultiEventCounter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();

    repo.update::<MultiEventCounter>(&"c1".to_string(), &())
        .execute(&ResetValue { new_value: 5 })
        .await
        .unwrap();

    repo.update::<MultiEventCounter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 3 })
        .await
        .unwrap();

    // Use events() via the EnumProjection's Projection impl
    let projection: EnumProjection = repo.load_projection(&()).await.unwrap();

    assert_eq!(projection.additions, 13); // 10 + 3
    assert_eq!(projection.resets, 1);
    assert_eq!(projection.last_value, Some(5));
}

#[tokio::test]
async fn events_for_loads_events_for_specific_aggregate_instance() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    // Create events for two different aggregate instances
    repo.create::<MultiEventCounter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();

    repo.create::<MultiEventCounter>(&"c2".to_string(), &())
        .execute(&AddValue { amount: 20 })
        .await
        .unwrap();

    repo.update::<MultiEventCounter>(&"c1".to_string(), &())
        .execute(&ResetValue { new_value: 5 })
        .await
        .unwrap();

    // Use events_for() via the EventsForProjection's Projection impl
    let projection: EventsForProjection = repo.load_projection(&"c1".to_string()).await.unwrap();

    assert_eq!(projection.additions, 10); // only c1's addition
    assert_eq!(projection.resets, 1);
    assert_eq!(projection.last_value, Some(5));
}

// ============================================================================
// Tests for projection snapshots (exercises Snapshots wrapper delegation)
// ============================================================================

/// One instance per counter, with Serialize/Deserialize for snapshot support.
#[derive(Debug, Default, Serialize, Deserialize, Projection)]
#[projection(aggregate = Counter, events(ValueAdded))]
struct SnapshotProjection {
    total: i32,
    event_count: u32,
}

impl ApplyProjection<ValueAdded> for SnapshotProjection {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ValueAdded,
    ) {
        self.total += event.amount;
        self.event_count += 1;
    }
}

/// Singleton snapshot projection (`InstanceId = ()`), used alongside the
/// `String`-keyed [`SnapshotProjection`] to prove one repository can snapshot
/// projections of differing instance-id types.
#[derive(Debug, Default, Serialize, Deserialize, Projection)]
#[projection(events(ValueAdded))]
struct GlobalTotal {
    sum: i32,
}

impl ApplyProjection<ValueAdded> for GlobalTotal {
    fn apply_projection(
        &mut self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ValueAdded,
    ) {
        self.sum += event.amount;
    }
}

#[tokio::test]
async fn one_repo_snapshots_projections_of_different_instance_id_types() {
    use sourcery::snapshot::inmemory::Store as SnapshotStore;

    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    repo.create::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();
    repo.update::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 5 })
        .await
        .unwrap();

    // One key-generic snapshot store serves BOTH a `String`-keyed projection
    // and a `()`-keyed singleton projection from the same repository over the
    // same event store. Before E3 this was impossible: the single ambient
    // `snapshot::Enabled<SS>` could key only one `InstanceId` type, and the
    // in-memory store was monomorphic in its key.
    let snaps = SnapshotStore::<u64>::new();

    let by_string: SnapshotProjection = repo
        .load_projection_with_snapshot(&"c1".to_string(), &snaps, snapshot::Policy::Always)
        .await
        .unwrap();
    let by_unit: GlobalTotal = repo
        .load_projection_with_snapshot(&(), &snaps, snapshot::Policy::Always)
        .await
        .unwrap();

    assert_eq!(by_string.total, 15);
    assert_eq!(by_unit.sum, 15);

    // Both snapshots coexist in the one store under distinct (kind, key) pairs;
    // re-loading the String-keyed projection resumes from its snapshot.
    repo.update::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 7 })
        .await
        .unwrap();
    let resumed: SnapshotProjection = repo
        .load_projection_with_snapshot(&"c1".to_string(), &snaps, snapshot::Policy::Always)
        .await
        .unwrap();
    assert_eq!(resumed.total, 22);
}

#[tokio::test]
async fn projection_with_snapshot_exercises_snapshots_wrapper_load() {
    use sourcery::snapshot::inmemory::Store as SnapshotStore;

    let store = inmemory::Store::new();
    // The projection snapshot store is passed explicitly and is independent of
    // any aggregate snapshot store.
    let snapshots = SnapshotStore::<u64>::new();
    let repo = Repository::new(store);

    // Add some events
    repo.create::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 10 })
        .await
        .unwrap();
    repo.update::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 20 })
        .await
        .unwrap();

    // Build projection with snapshot support
    let projection: SnapshotProjection = repo
        .load_projection_with_snapshot(&"c1".to_string(), &snapshots, snapshot::Policy::Always)
        .await
        .unwrap();

    assert_eq!(projection.total, 30);
    assert_eq!(projection.event_count, 2);
}

#[tokio::test]
async fn projection_with_snapshot_saves_snapshot_after_load() {
    use sourcery::snapshot::inmemory::Store as SnapshotStore;

    let store = inmemory::Store::new();
    let snapshots = SnapshotStore::<u64>::new();
    let repo = Repository::new(store);

    // Add events
    repo.create::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 5 })
        .await
        .unwrap();

    // Load projection with snapshot - this should save a snapshot after load
    let instance_id = "c1".to_string();
    let projection: SnapshotProjection = repo
        .load_projection_with_snapshot(&instance_id, &snapshots, snapshot::Policy::Always)
        .await
        .unwrap();

    assert_eq!(projection.total, 5);

    // Add more events
    repo.update::<Counter>(&"c1".to_string(), &())
        .execute(&AddValue { amount: 7 })
        .await
        .unwrap();

    // Load again - should now use the snapshot from before
    let projection: SnapshotProjection = repo
        .load_projection_with_snapshot(&instance_id, &snapshots, snapshot::Policy::Always)
        .await
        .unwrap();

    // Should have both events (5 + 7)
    assert_eq!(projection.total, 12);
    assert_eq!(projection.event_count, 2);
}

// ============================================================================
// Aggregates sharing an event kind
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DoorOpened {
    door: u32,
}

impl DomainEvent for DoorOpened {
    const KIND: &'static str = "opened";
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TicketOpened {
    title: String,
}

impl DomainEvent for TicketOpened {
    const KIND: &'static str = "opened";
}

#[derive(Default, Aggregate)]
#[aggregate(id = String, events(DoorOpened))]
struct Door;

impl Apply<DoorOpened> for Door {
    fn apply(&mut self, _: &DoorOpened) {}
}

#[derive(Default, Aggregate)]
#[aggregate(id = String, events(TicketOpened))]
struct Ticket;

impl Apply<TicketOpened> for Ticket {
    fn apply(&mut self, _: &TicketOpened) {}
}

#[derive(Debug, Default)]
struct Opened {
    doors: Vec<u32>,
    tickets: Vec<String>,
}

impl Projection for Opened {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "opened";

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        projection::Filters::new()
            .events_for::<Door>(&"d1".to_string())
            .events_for::<Ticket>(&"t1".to_string())
    }
}

impl ApplyProjection<DoorEvent> for Opened {
    fn apply_projection(&mut self, _: EventContext<'_, String, ()>, event: &DoorEvent) {
        let DoorEvent::DoorOpened(event) = event;
        self.doors.push(event.door);
    }
}

impl ApplyProjection<TicketEvent> for Opened {
    fn apply_projection(&mut self, _: EventContext<'_, String, ()>, event: &TicketEvent) {
        let TicketEvent::TicketOpened(event) = event;
        self.tickets.push(event.title.clone());
    }
}

#[tokio::test]
async fn events_sharing_a_kind_reach_their_own_aggregates_handler() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    repo.seed_events::<Door>(&"d1".to_string(), vec![DoorOpened { door: 7 }.into()])
        .await
        .unwrap();
    let title = "broken hinge".to_string();
    repo.seed_events::<Ticket>(
        &"t1".to_string(),
        vec![
            TicketOpened {
                title: title.clone(),
            }
            .into(),
        ],
    )
    .await
    .unwrap();

    let opened: Opened = repo.load_projection(&()).await.unwrap();

    assert_eq!(opened.doors, [7]);
    assert_eq!(opened.tickets, [title]);
}

// ============================================================================
// Overlapping filters
// ============================================================================

/// Registers overlapping filters for two event types: `DoorOpened` twice, and
/// the `DoorEvent` sum type once.
#[derive(Debug, Default)]
struct Overlapping {
    opened: Vec<u32>,
    events: Vec<u32>,
}

impl Projection for Overlapping {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "overlapping";

    fn init((): &()) -> Self {
        Self::default()
    }

    fn filters<S>((): &()) -> projection::Filters<S, Self>
    where
        S: event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        let id = "d1".to_string();
        projection::Filters::new()
            .event::<DoorOpened>()
            .event_for::<Door, DoorOpened>(&id)
            .events_for::<Door>(&id)
    }
}

impl ApplyProjection<DoorOpened> for Overlapping {
    fn apply_projection(&mut self, _: EventContext<'_, String, ()>, event: &DoorOpened) {
        self.opened.push(event.door);
    }
}

impl ApplyProjection<DoorEvent> for Overlapping {
    fn apply_projection(&mut self, _: EventContext<'_, String, ()>, event: &DoorEvent) {
        let DoorEvent::DoorOpened(event) = event;
        self.events.push(event.door);
    }
}

#[tokio::test]
async fn overlapping_filters_reach_each_handler_once() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    for (id, door) in [("d1", 1), ("d2", 2)] {
        repo.seed_events::<Door>(&id.to_string(), vec![DoorOpened { door }.into()])
            .await
            .unwrap();
    }

    let projection: Overlapping = repo.load_projection(&()).await.unwrap();

    assert_eq!(projection.opened, [1, 2]);
    assert_eq!(projection.events, [1]);
}

/// An event that `MultiEventCounter` doesn't list, as if it had been removed.
#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "value-doubled")]
struct ValueDoubled;

#[tokio::test]
async fn events_for_reports_an_event_the_aggregate_does_not_list() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "c1".to_string();
    repo.seed_events::<MultiEventCounter>(&id, vec![ValueAdded { amount: 1 }.into()])
        .await
        .unwrap();
    repo.inject_event(MultiEventCounter::KIND, &id, ValueDoubled, ())
        .await
        .unwrap();

    let error = repo
        .load_projection::<EventsForProjection>(&id)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, projection::Error::EventDecode(event::DecodeError::UnknownKind { kind, .. }) if kind == ValueDoubled::KIND),
        "{error}"
    );

    // Another aggregate isn't affected.
    let other = repo
        .load_projection::<EventsForProjection>(&"c2".to_string())
        .await
        .unwrap();
    assert_eq!(other.additions, 0);

    // `events()` only asks for the kinds that the enum lists.
    let all = repo.load_projection::<EnumProjection>(&()).await.unwrap();
    assert_eq!(all.additions, 1);
}

#[tokio::test]
async fn unlisted_event_stops_a_running_subscription() {
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "c1".to_string();
    repo.seed_events::<MultiEventCounter>(&id, vec![ValueAdded { amount: 1 }.into()])
        .await
        .unwrap();
    let subscription = repo
        .subscribe::<EventsForProjection>(id.clone())
        .start()
        .await
        .unwrap();

    repo.inject_event(MultiEventCounter::KIND, &id, ValueDoubled, ())
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        while subscription.is_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the subscription should stop by itself");
    assert_eq!(subscription.current().additions, 1);
    let error = subscription.stop().await.unwrap_err();
    assert!(
        matches!(&error, subscription::Error::EventDecode(event::DecodeError::UnknownKind { kind, .. }) if kind == ValueDoubled::KIND),
        "{error}"
    );
}

// ============================================================================
// Snapshots of a projection whose events have changed
// ============================================================================

/// Define a version of the "log" projection, which records the events it
/// receives.
macro_rules! log_projection {
    ($name:ident, $($event:ident),+) => {
        #[derive(Clone, Debug, Default, Serialize, Deserialize, Projection)]
        #[projection(kind = "log", events($($event),+))]
        struct $name(Vec<String>);

        $(impl ApplyProjection<$event> for $name {
            fn apply_projection(&mut self, ctx: EventContext<'_, String, ()>, _: &$event) {
                self.0.push(ctx.event_kind.to_string());
            }
        })+

        impl From<$name> for Vec<String> {
            fn from(log: $name) -> Self {
                log.0
            }
        }
    };
}

log_projection!(LogV1, ValueAdded);
log_projection!(LogV2, ValueAdded, ValueDoubled);
log_projection!(LogV2Reordered, ValueDoubled, ValueAdded);

/// The two ways to load a projection that has snapshots.
#[derive(Clone, Copy, Debug)]
enum Via {
    Load,
    Subscribe,
}

impl Via {
    async fn log<P>(
        self,
        repo: &Repository<inmemory::Store<String, ()>>,
        snapshots: &snapshot::inmemory::Store<u64>,
    ) -> Vec<String>
    where
        P: Projection<AggregateId = String, InstanceId = (), Metadata = ()>
            + Clone
            + Serialize
            + serde::de::DeserializeOwned
            + Into<Vec<String>>
            + Send
            + Sync
            + 'static,
    {
        let policy = snapshot::Policy::Always;
        let projection: P = match self {
            Self::Load => repo
                .load_projection_with_snapshot(&(), snapshots, policy)
                .await
                .unwrap(),
            Self::Subscribe => {
                let subscription = repo
                    .subscribe::<P>(())
                    .with_snapshots(snapshots.clone(), policy)
                    .start()
                    .await
                    .unwrap();
                let projection = subscription.current();
                subscription.stop().await.unwrap();
                projection
            }
        };
        projection.into()
    }
}

/// A repository with one event of each of these kinds, in this order.
async fn repo_with_log(kinds: &[&str]) -> Repository<inmemory::Store<String, ()>> {
    let repo = Repository::new(inmemory::Store::new());
    let id = "c1".to_string();
    for kind in kinds {
        if *kind == ValueAdded::KIND {
            let event = ValueAdded { amount: 1 };
            repo.inject_event("log", &id, event, ()).await.unwrap();
        } else {
            repo.inject_event("log", &id, ValueDoubled, ())
                .await
                .unwrap();
        }
    }
    repo
}

#[tokio::test]
async fn changing_a_projections_events_rebuilds_it() {
    let (added, doubled) = (ValueAdded::KIND, ValueDoubled::KIND);

    for via in [Via::Load, Via::Subscribe] {
        // In the second case, both versions save at the same position, which a
        // store would ignore if they shared a snapshot.
        for history in [[added, doubled], [doubled, added]] {
            let repo = repo_with_log(&history).await;
            let snapshots = snapshot::inmemory::Store::new();

            assert_eq!(via.log::<LogV1>(&repo, &snapshots).await, [added]);
            assert_eq!(via.log::<LogV2>(&repo, &snapshots).await, history);

            // Both versions now have a snapshot, so they can run side by side.
            // With no events to replay, the state can only come from there.
            let empty = Repository::new(inmemory::Store::new());
            assert_eq!(via.log::<LogV1>(&empty, &snapshots).await, [added]);
            assert_eq!(via.log::<LogV2>(&empty, &snapshots).await, history);
        }
    }
}

#[tokio::test]
async fn reordering_a_projections_events_keeps_its_snapshot() {
    let history = [ValueAdded::KIND, ValueDoubled::KIND];

    for via in [Via::Load, Via::Subscribe] {
        let repo = repo_with_log(&history).await;
        let snapshots = snapshot::inmemory::Store::new();
        via.log::<LogV2>(&repo, &snapshots).await;

        let empty = Repository::new(inmemory::Store::new());
        let resumed = via.log::<LogV2Reordered>(&empty, &snapshots).await;
        assert_eq!(resumed, history, "{via:?}");
    }
}
