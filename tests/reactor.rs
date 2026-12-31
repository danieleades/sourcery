//! Integration tests for reactor functionality.

#![cfg(feature = "test-util")]

use std::{
    future::Future,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sourcery::{
    Aggregate, Apply, Created, DomainEvent, EventContext, Handle, HandleCreate, React, Reactor,
    Repository, command,
    event::{self, Uuid, inmemory},
    reactor::{self, RetryPolicy},
    snapshot::{self, Snapshot, Store as _},
    subscription,
    test::RepositoryExt,
};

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

#[derive(Clone, Reactor)]
#[reactor(kind = "recording-reactor", events(ItemAdded))]
struct RecordingReactor {
    seen: Arc<Mutex<Vec<String>>>,
}

impl RecordingReactor {
    const fn new(seen: Arc<Mutex<Vec<String>>>) -> Self {
        Self { seen }
    }
}

impl React<ItemAdded> for RecordingReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let seen = Arc::clone(&self.seen);
        let name = event.name.clone();
        async move {
            seen.lock().expect("seen lock poisoned").push(name);
            Ok(())
        }
    }
}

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

#[tokio::test]
async fn caught_up_waits_for_historical_events() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "banana").await;

    let seen = Arc::new(Mutex::new(Vec::new()));
    let reactor = repo
        .react(RecordingReactor::new(Arc::clone(&seen)))
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();

    assert_eq!(
        *seen.lock().expect("seen lock poisoned"),
        vec!["apple".to_string(), "banana".to_string()]
    );

    reactor.stop().await.unwrap();
}

#[tokio::test]
async fn reactor_wait_for_resolves_after_live_event() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reactor = repo
        .react(RecordingReactor::new(Arc::clone(&seen)))
        .start()
        .await
        .unwrap();

    let token = repo
        .create::<Inventory>(&"inv1".to_string(), &())
        .tracked()
        .execute(&AddItem {
            name: "cherry".to_string(),
        })
        .await
        .unwrap()
        .expect("token");

    tokio::time::timeout(std::time::Duration::from_secs(5), reactor.wait_for(token))
        .await
        .expect("reactor wait_for must not hang")
        .expect("reactor reached token");

    assert_eq!(
        *seen.lock().expect("seen lock poisoned"),
        vec!["cherry".to_string()]
    );

    reactor.stop().await.unwrap();
}

#[tokio::test]
async fn reactor_with_checkpoints_resumes_after_persisted_checkpoint() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let checkpoints = sourcery::snapshot::inmemory::Store::<u64>::new();

    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "banana").await;

    let first_seen = Arc::new(Mutex::new(Vec::new()));
    let first = repo
        .react(RecordingReactor::new(Arc::clone(&first_seen)))
        .with_checkpoints(checkpoints.clone(), snapshot::Policy::Always)
        .start()
        .await
        .unwrap();
    first.caught_up().await.unwrap();
    first.stop().await.unwrap();

    add_item(&repo, "inv1", "cherry").await;

    let second_seen = Arc::new(Mutex::new(Vec::new()));
    let second = repo
        .react(RecordingReactor::new(Arc::clone(&second_seen)))
        .with_checkpoints(checkpoints, snapshot::Policy::Always)
        .start()
        .await
        .unwrap();
    second.caught_up().await.unwrap();

    assert_eq!(
        *first_seen.lock().expect("seen lock poisoned"),
        vec!["apple".to_string(), "banana".to_string()]
    );
    assert_eq!(
        *second_seen.lock().expect("seen lock poisoned"),
        vec!["cherry".to_string()]
    );

    second.stop().await.unwrap();
}

/// Start a reactor, wait for it to catch up, and return it with what it
/// received.
async fn caught_up_recorder(
    repo: &Repository<inmemory::Store<String, ()>>,
    checkpoints: &snapshot::inmemory::Store<u64>,
    policy: snapshot::Policy,
) -> (
    reactor::Running<u64, inmemory::Error, snapshot::inmemory::Error>,
    Vec<String>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reactor = repo
        .react(RecordingReactor::new(Arc::clone(&seen)))
        .with_checkpoints(checkpoints.clone(), policy)
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();
    let seen = seen.lock().expect("seen lock poisoned").clone();
    (reactor, seen)
}

#[tokio::test]
async fn reactor_with_batched_checkpoints_resumes_from_last_persisted_batch() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = snapshot::inmemory::Store::new();
    for name in ["apple", "banana", "cherry"] {
        add_item(&repo, "inv1", name).await;
    }

    let policy = snapshot::Policy::Every(2);
    let (first, seen) = caught_up_recorder(&repo, &checkpoints, policy).await;
    assert_eq!(seen, ["apple", "banana", "cherry"]);

    // The first reactor hasn't been stopped, so this is what a restart after a
    // crash would find: a checkpoint at "banana".
    let (second, seen) = caught_up_recorder(&repo, &checkpoints, policy).await;
    assert_eq!(seen, ["cherry"]);

    first.stop().await.unwrap();
    second.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_a_reactor_saves_its_progress_unless_the_policy_is_never() {
    for (policy, seen_after_restart) in [
        (snapshot::Policy::Every(100), vec!["cherry"]),
        (snapshot::Policy::Never, vec!["apple", "banana", "cherry"]),
    ] {
        let repo = Repository::new(inmemory::Store::new());
        let checkpoints = snapshot::inmemory::Store::new();
        add_item(&repo, "inv1", "apple").await;
        add_item(&repo, "inv1", "banana").await;

        let (first, seen) = caught_up_recorder(&repo, &checkpoints, policy).await;
        assert_eq!(seen, ["apple", "banana"]);
        first.stop().await.unwrap();

        add_item(&repo, "inv1", "cherry").await;
        let (second, seen) = caught_up_recorder(&repo, &checkpoints, policy).await;
        assert_eq!(seen, seen_after_restart, "{policy:?}");
        second.stop().await.unwrap();
    }
}

/// Records each item, but can't handle a "sprout" until it is told to.
#[derive(Reactor)]
#[reactor(kind = "picky-reactor", events(ItemAdded))]
struct PickyReactor {
    seen: Arc<Mutex<Vec<String>>>,
    accepts_sprouts: bool,
}

impl React<ItemAdded> for PickyReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.seen
            .lock()
            .expect("seen lock poisoned")
            .push(event.name.clone());
        std::future::ready(if event.name == "sprout" && !self.accepts_sprouts {
            Err(reactor::Failure::retry(io::Error::other("no sprouts")))
        } else {
            Ok(())
        })
    }
}

#[tokio::test]
async fn stopping_a_reactor_during_a_retry_saves_only_what_it_finished() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = snapshot::inmemory::Store::<u64>::new();
    let start = async |accepts_sprouts| {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reactor = repo
            .react(PickyReactor {
                seen: Arc::clone(&seen),
                accepts_sprouts,
            })
            .with_checkpoints(checkpoints.clone(), snapshot::Policy::Every(100))
            .with_retry(RetryPolicy::exponential(
                Duration::from_secs(60),
                Duration::from_secs(60),
                None,
            ))
            .start()
            .await
            .unwrap();
        (reactor, seen)
    };
    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "sprout").await;

    let (first, seen) = start(false).await;
    while seen.lock().expect("seen lock poisoned").len() < 2 {
        tokio::task::yield_now().await;
    }
    tokio::time::timeout(Duration::from_secs(5), first.stop())
        .await
        .expect("stopping must interrupt the retry")
        .unwrap();

    let (second, seen) = start(true).await;
    second.caught_up().await.unwrap();
    assert_eq!(*seen.lock().expect("seen lock poisoned"), ["sprout"]);
    second.stop().await.unwrap();
}

/// Fails its first `remaining_failures` reactions with a retryable error, then
/// records the event name on success.
#[derive(Clone, Reactor)]
#[reactor(kind = "flaky-reactor", events(ItemAdded))]
struct FlakyReactor {
    remaining_failures: Arc<Mutex<usize>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl React<ItemAdded> for FlakyReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let remaining = Arc::clone(&self.remaining_failures);
        let seen = Arc::clone(&self.seen);
        let name = event.name.clone();
        async move {
            let should_fail = {
                let mut remaining = remaining.lock().expect("remaining lock poisoned");
                if *remaining > 0 {
                    *remaining -= 1;
                    true
                } else {
                    false
                }
            };
            if should_fail {
                return Err(reactor::Failure::retry(io::Error::other("transient")));
            }
            seen.lock().expect("seen lock poisoned").push(name);
            Ok(())
        }
    }
}

#[tokio::test]
async fn reactor_retries_transient_failures_then_succeeds() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    add_item(&repo, "inv1", "apple").await;

    let seen = Arc::new(Mutex::new(Vec::new()));
    let reactor = repo
        .react(FlakyReactor {
            remaining_failures: Arc::new(Mutex::new(2)),
            seen: Arc::clone(&seen),
        })
        .with_retry(RetryPolicy::exponential(
            Duration::from_millis(1),
            Duration::from_millis(5),
            Some(10),
        ))
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();

    // The event is recorded exactly once despite the two transient failures.
    assert_eq!(
        *seen.lock().expect("seen lock poisoned"),
        vec!["apple".to_string()]
    );

    reactor.stop().await.unwrap();
}

#[tokio::test]
async fn reactor_that_cannot_catch_up_still_starts() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv1", "apple").await;

    let remaining_failures = Arc::new(Mutex::new(usize::MAX));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let start = || async {
        let builder = repo
            .react(FlakyReactor {
                remaining_failures: Arc::clone(&remaining_failures),
                seen: Arc::clone(&seen),
            })
            .with_retry(quick_retry(None));
        tokio::time::timeout(Duration::from_secs(5), builder.start())
            .await
            .expect("start must not wait for the failing event")
            .unwrap()
    };

    // It can be stopped while it's still retrying.
    let reactor = start().await;
    let waited = tokio::time::timeout(Duration::from_millis(50), reactor.caught_up()).await;
    assert!(waited.is_err(), "the event is still failing");
    tokio::time::timeout(Duration::from_secs(5), reactor.stop())
        .await
        .expect("stop must interrupt the retries")
        .unwrap();
    assert!(seen.lock().unwrap().is_empty());

    // Giving up on waiting leaves it running, so it can still catch up.
    let reactor = start().await;
    let waited = tokio::time::timeout(Duration::from_millis(50), reactor.caught_up()).await;
    assert!(waited.is_err(), "the event is still failing");
    assert!(reactor.is_running());
    *remaining_failures.lock().unwrap() = 0;
    tokio::time::timeout(Duration::from_secs(5), reactor.caught_up())
        .await
        .expect("the event has stopped failing")
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), ["apple"]);
    reactor.stop().await.unwrap();
}

/// Reacts to every `ItemAdded` with a configurable [`reactor::Failure`].
#[derive(Clone, Reactor)]
#[reactor(kind = "always-fails-reactor", events(ItemAdded))]
struct AlwaysFailsReactor {
    fatal: bool,
}

impl React<ItemAdded> for AlwaysFailsReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        _event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let fatal = self.fatal;
        async move {
            let error = io::Error::other("boom");
            if fatal {
                Err(reactor::Failure::fatal(error))
            } else {
                Err(reactor::Failure::retry(error))
            }
        }
    }
}

/// Check that a reactor fails before it catches up, and return the reason.
async fn failure_during_catch_up<CheckpointError>(
    reactor: reactor::Running<u64, inmemory::Error, CheckpointError>,
) -> reactor::Error<inmemory::Error, CheckpointError>
where
    CheckpointError: std::error::Error + Send + 'static,
{
    let waited = tokio::time::timeout(Duration::from_secs(5), reactor.caught_up())
        .await
        .expect("caught_up must notice the failure");
    assert!(matches!(waited, Err(subscription::WaitError::Stopped)));
    reactor.stop().await.unwrap_err()
}

#[tokio::test]
async fn reactor_fatal_error_surfaces_as_reaction_error() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    add_item(&repo, "inv1", "apple").await;

    let reactor = repo
        .react(AlwaysFailsReactor { fatal: true })
        .start()
        .await
        .unwrap();

    let error = failure_during_catch_up(reactor).await;
    assert!(matches!(error, reactor::Error::Reaction(_)));
}

#[tokio::test]
async fn a_failed_reactor_saves_what_it_finished_unless_the_policy_is_never() {
    for (policy, seen_after_restart) in [
        (snapshot::Policy::Every(100), vec!["sprout"]),
        (snapshot::Policy::Never, vec!["apple", "banana", "sprout"]),
    ] {
        let repo = Repository::new(inmemory::Store::new());
        let checkpoints = snapshot::inmemory::Store::<u64>::new();
        for name in ["apple", "banana", "sprout"] {
            add_item(&repo, "inv1", name).await;
        }
        let start = async |accepts_sprouts| {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let reactor = repo
                .react(PickyReactor {
                    seen: Arc::clone(&seen),
                    accepts_sprouts,
                })
                .with_checkpoints(checkpoints.clone(), policy)
                .with_retry(quick_retry(Some(0)))
                .start()
                .await
                .unwrap();
            (reactor, seen)
        };

        let (first, _) = start(false).await;
        let error = failure_during_catch_up(first).await;
        assert!(matches!(error, reactor::Error::Reaction(_)));

        let (second, seen) = start(true).await;
        second.caught_up().await.unwrap();
        second.stop().await.unwrap();
        assert_eq!(*seen.lock().unwrap(), seen_after_restart, "{policy:?}");
    }
}

#[tokio::test]
async fn a_failed_reactor_that_cannot_save_reports_the_first_error() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "sprout").await;
    let checkpoints = FlakyCheckpointStore::new(1);

    let reactor = repo
        .react(PickyReactor {
            seen: Arc::new(Mutex::new(Vec::new())),
            accepts_sprouts: false,
        })
        .with_checkpoints(checkpoints.clone(), snapshot::Policy::Every(100))
        .with_retry(quick_retry(Some(0)))
        .start()
        .await
        .unwrap();

    let error = failure_during_catch_up(reactor).await;
    assert!(matches!(error, reactor::Error::Reaction(_)), "{error}");
    let failures_left = checkpoints.failures.load(Ordering::SeqCst);
    assert_eq!(failures_left, 0, "it must have tried to save");
}

#[tokio::test]
async fn reactor_exhausting_max_retries_surfaces_as_reaction_error() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    add_item(&repo, "inv1", "apple").await;

    let reactor = repo
        .react(AlwaysFailsReactor { fatal: false })
        .with_retry(quick_retry(Some(2)))
        .start()
        .await
        .unwrap();

    let error = failure_during_catch_up(reactor).await;
    assert!(matches!(error, reactor::Error::Reaction(_)));
}

/// Issues a command in reaction to an event: mirrors each `ItemAdded` from
/// `source_id` into the "mirror" inventory. Scoped with `event_for` so its own
/// writes do not feed back into it.
#[derive(Clone)]
struct MirroringReactor {
    store: inmemory::Store<String, ()>,
    source_id: String,
}

impl Reactor for MirroringReactor {
    type AggregateId = String;
    type InstanceId = String;
    type Metadata = ();

    const KIND: &'static str = "mirroring-reactor";

    fn instance_id(&self) -> &String {
        &self.source_id
    }

    fn filters<S>(source_id: &String) -> reactor::Filters<S, Self>
    where
        S: sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        reactor::Filters::new().event_for::<Inventory, ItemAdded>(source_id)
    }
}

impl React<ItemAdded> for MirroringReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let store = self.store.clone();
        let name = event.name.clone();
        async move {
            let repo = Repository::new(store);
            let id = "mirror".to_string();
            let command = AddItem { name };
            repo.upsert::<Inventory>(&id, &())
                .execute(&command)
                .await
                .map_err(|error| reactor::Failure::retry(io::Error::other(error.to_string())))?;
            Ok(())
        }
    }
}

#[tokio::test]
async fn reactor_issues_commands_in_reaction_to_events() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store.clone());

    let reactor = repo
        .react(MirroringReactor {
            store: store.clone(),
            source_id: "inv1".to_string(),
        })
        .start()
        .await
        .unwrap();

    repo.create::<Inventory>(&"inv1".to_string(), &())
        .tracked()
        .execute(&AddItem {
            name: "apple".to_string(),
        })
        .await
        .unwrap()
        .expect("token");

    let token = repo
        .update::<Inventory>(&"inv1".to_string(), &())
        .tracked()
        .execute(&AddItem {
            name: "banana".to_string(),
        })
        .await
        .unwrap()
        .expect("token");

    tokio::time::timeout(Duration::from_secs(5), reactor.wait_for(token))
        .await
        .expect("reactor wait_for must not hang")
        .expect("reactor reached token");

    // Each source `ItemAdded` drove one upsert into the mirror inventory.
    let mirror = repo
        .load::<Inventory>(&"mirror".to_string())
        .await
        .unwrap()
        .expect("mirror inventory exists");
    assert_eq!(mirror.count, 2);

    reactor.stop().await.unwrap();
}

/// Checkpoint store that always returns an error on `load`.
struct UnreachableCheckpointStore;

impl snapshot::Store<()> for UnreachableCheckpointStore {
    type Error = io::Error;
    type Position = u64;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "the explicit Future form would make the Send bound depend on T; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load<T>(
        &self,
        _kind: &str,
        (): &(),
    ) -> Result<Option<Snapshot<Self::Position, T>>, Self::Error>
    where
        T: serde::de::DeserializeOwned,
    {
        Err(io::Error::other("checkpoint store unreachable"))
    }

    fn save<T>(
        &self,
        _: &str,
        (): &(),
        _: Snapshot<Self::Position, T>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Ok(()))
    }
}

#[tokio::test]
async fn reactor_checkpoint_load_failure_surfaces_as_checkpoint_error() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    let result = repo
        .react(RecordingReactor::new(Arc::new(Mutex::new(Vec::new()))))
        .with_checkpoints(UnreachableCheckpointStore, snapshot::Policy::Always)
        .start()
        .await;

    assert!(
        matches!(result, Err(reactor::StartError::Checkpoint(_))),
        "a failing checkpoint store should surface as reactor::StartError::Checkpoint"
    );
}

/// Without a checkpoint store, there is no checkpoint error to handle. This
/// only has to compile.
#[tokio::test]
async fn without_checkpoints_there_is_no_checkpoint_error() {
    let repo = Repository::new(inmemory::Store::new());
    let reactor = RecordingReactor::new(Arc::new(Mutex::new(Vec::new())));

    let reactor = match repo.react(reactor).start().await {
        Ok(reactor) => reactor,
        Err(reactor::StartError::Store(error)) => panic!("{error}"),
    };
    match reactor.stop().await {
        Ok(()) => {}
        Err(reactor::Error::Runner(error)) => panic!("{error}"),
        Err(reactor::Error::Reaction(error)) => panic!("{error}"),
    }
}

/// Checkpoint store whose first `failures` saves fail.
#[derive(Clone)]
struct FlakyCheckpointStore {
    failures: Arc<AtomicUsize>,
    inner: sourcery::snapshot::inmemory::Store<u64>,
}

impl FlakyCheckpointStore {
    fn new(failures: usize) -> Self {
        Self {
            failures: Arc::new(AtomicUsize::new(failures)),
            inner: sourcery::snapshot::inmemory::Store::new(),
        }
    }
}

impl snapshot::Store<()> for FlakyCheckpointStore {
    type Error = io::Error;
    type Position = u64;

    async fn load<T>(&self, kind: &str, (): &()) -> Result<Option<Snapshot<u64, T>>, io::Error>
    where
        T: serde::de::DeserializeOwned,
    {
        self.inner.load(kind, &()).await.map_err(io::Error::other)
    }

    async fn save<T>(&self, kind: &str, (): &(), new: Snapshot<u64, T>) -> Result<(), io::Error>
    where
        T: Serialize + Send,
    {
        // Only one task saves, so this doesn't need to be one atomic step.
        let failures = self.failures.load(Ordering::SeqCst);
        if failures > 0 {
            self.failures.store(failures - 1, Ordering::SeqCst);
            return Err(io::Error::other("checkpoint store unreachable"));
        }
        self.inner
            .save(kind, &(), new)
            .await
            .map_err(io::Error::other)
    }
}

fn quick_retry(max_retries: Option<usize>) -> RetryPolicy {
    RetryPolicy::exponential(
        Duration::from_millis(1),
        Duration::from_millis(1),
        max_retries,
    )
}

#[tokio::test]
async fn reactor_survives_failing_to_save_its_checkpoint() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = FlakyCheckpointStore::new(3);
    let seen = Arc::new(Mutex::new(Vec::new()));
    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "banana").await;

    let reactor = repo
        .react(RecordingReactor::new(Arc::clone(&seen)))
        .with_checkpoints(checkpoints.clone(), snapshot::Policy::Always)
        .with_retry(quick_retry(None))
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();
    reactor.stop().await.unwrap();

    // The failed saves are retried without repeating any reactions.
    assert_eq!(*seen.lock().unwrap(), ["apple", "banana"]);
    let saved = checkpoints
        .load::<()>(RecordingReactor::KIND, &())
        .await
        .unwrap();
    assert_eq!(saved.map(|saved| saved.position), Some(1));
}

#[tokio::test]
async fn reactor_stops_when_checkpoint_retries_run_out() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv1", "apple").await;

    let reactor = repo
        .react(RecordingReactor::new(Arc::new(Mutex::new(Vec::new()))))
        .with_checkpoints(
            FlakyCheckpointStore::new(usize::MAX),
            snapshot::Policy::Always,
        )
        .with_retry(quick_retry(Some(2)))
        .start()
        .await
        .unwrap();

    let error = failure_during_catch_up(reactor).await;
    let reactor::Error::Checkpoint(error) = error else {
        panic!("expected a checkpoint error, got {error}");
    };
    assert_eq!(error.to_string(), "checkpoint store unreachable");
}

#[tokio::test]
async fn reactor_can_be_stopped_while_retrying_its_checkpoint() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = FlakyCheckpointStore::new(usize::MAX);
    let reactor = repo
        .react(RecordingReactor::new(Arc::new(Mutex::new(Vec::new()))))
        .with_checkpoints(checkpoints.clone(), snapshot::Policy::Always)
        .with_retry(RetryPolicy::exponential(
            Duration::from_secs(60),
            Duration::from_secs(60),
            None,
        ))
        .start()
        .await
        .unwrap();
    add_item(&repo, "inv1", "apple").await;
    while checkpoints.failures.load(Ordering::SeqCst) == usize::MAX {
        tokio::task::yield_now().await;
    }

    let stopped = tokio::time::timeout(Duration::from_secs(5), reactor.stop()).await;

    // Progress is still unsaved, which the caller is told about.
    assert!(matches!(stopped, Ok(Err(reactor::Error::Checkpoint(_)))));
}

#[tokio::test]
async fn stopping_a_reactor_reports_progress_it_cannot_save() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = FlakyCheckpointStore::new(1);
    let reactor = repo
        .react(RecordingReactor::new(Arc::new(Mutex::new(Vec::new()))))
        .with_checkpoints(checkpoints, snapshot::Policy::Every(100))
        .start()
        .await
        .unwrap();
    // With nothing to save, it doesn't try to.
    reactor.stop().await.unwrap();

    add_item(&repo, "inv1", "apple").await;
    let reactor = repo
        .react(RecordingReactor::new(Arc::new(Mutex::new(Vec::new()))))
        .with_checkpoints(FlakyCheckpointStore::new(1), snapshot::Policy::Every(100))
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();
    let error = reactor.stop().await.unwrap_err();
    assert!(matches!(error, reactor::Error::Checkpoint(_)));
}

#[tokio::test]
async fn reactor_handle_reports_liveness_and_progress() {
    // `is_running()` and `processed()` are the observable state API on a live
    // reactor handle; verify their semantics before and after handling an
    // event.
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    let seen = Arc::new(Mutex::new(Vec::new()));

    let reactor = repo
        .react(RecordingReactor::new(Arc::clone(&seen)))
        .start()
        .await
        .unwrap();

    // Reactor just started on an empty store — no events processed yet.
    assert!(reactor.is_running(), "reactor must be running after start");
    assert!(
        reactor.processed().is_none(),
        "processed must be None before the first event"
    );

    let token = repo
        .create::<Inventory>(&"inv1".to_string(), &())
        .tracked()
        .execute(&AddItem {
            name: "fig".to_string(),
        })
        .await
        .unwrap()
        .expect("token");

    tokio::time::timeout(Duration::from_secs(5), reactor.wait_for(token))
        .await
        .expect("reactor wait_for must not hang")
        .expect("reactor reached token");

    assert!(
        reactor.processed().is_some(),
        "processed must advance after an event is handled"
    );
    assert!(reactor.is_running(), "reactor must still be running");

    reactor.stop().await.unwrap();
}

/// Rejects one item, and panics on another.
#[derive(Reactor)]
#[reactor(kind = "fussy-reactor", events(ItemAdded))]
struct FussyReactor;

impl React<ItemAdded> for FussyReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        assert_ne!(event.name, "wasp");
        std::future::ready(if event.name == "sprout" {
            Err(reactor::Failure::fatal(std::io::Error::other("no sprouts")))
        } else {
            Ok(())
        })
    }
}

#[tokio::test]
async fn stopped_waits_for_the_reactor_to_fail() {
    let repo = Repository::new(inmemory::Store::new());
    let reactor = repo.react(FussyReactor).start().await.unwrap();

    // It isn't woken by progress.
    add_item(&repo, "inv1", "apple").await;
    let healthy = tokio::time::timeout(Duration::from_millis(50), reactor.stopped()).await;
    assert!(healthy.is_err(), "a healthy reactor hasn't stopped");
    assert!(reactor.processed().is_some());

    add_item(&repo, "inv1", "sprout").await;
    tokio::time::timeout(Duration::from_secs(5), reactor.stopped())
        .await
        .expect("the reactor has failed");
    let error = reactor.stop().await.unwrap_err();
    assert!(matches!(error, reactor::Error::Reaction(_)));
}

#[tokio::test]
async fn caught_up_covers_only_events_from_before_the_start() {
    let repo = Repository::new(inmemory::Store::new());

    // Without any history, there is nothing to wait for.
    let reactor = repo.react(FussyReactor).start().await.unwrap();
    tokio::time::timeout(Duration::ZERO, reactor.caught_up())
        .await
        .expect("caught_up must return straight away")
        .unwrap();
    reactor.stop().await.unwrap();

    add_item(&repo, "inv1", "apple").await;
    let reactor = repo.react(FussyReactor).start().await.unwrap();
    reactor.caught_up().await.unwrap();

    // A later failure doesn't change that it caught up.
    add_item(&repo, "inv1", "sprout").await;
    tokio::time::timeout(Duration::from_secs(5), reactor.stopped())
        .await
        .expect("the reactor has failed");
    reactor.caught_up().await.unwrap();
    assert!(reactor.stop().await.is_err());
}

#[tokio::test]
async fn stopped_notices_a_panic() {
    let repo = Repository::new(inmemory::Store::new());
    let reactor = repo.react(FussyReactor).start().await.unwrap();

    add_item(&repo, "inv1", "wasp").await;
    tokio::time::timeout(Duration::from_secs(5), reactor.stopped())
        .await
        .expect("the reactor has panicked");
    let error = reactor.stop().await.unwrap_err();
    assert!(matches!(
        error,
        reactor::Error::Runner(subscription::Error::TaskPanicked)
    ));
}

/// A reactor that uses [`reactor::Filters::events_for`] to subscribe to every
/// event kind emitted by a specific aggregate instance rather than a single
/// event type.
#[derive(Clone)]
struct AllEventsReactor {
    count: Arc<Mutex<usize>>,
    source_id: String,
}

impl Reactor for AllEventsReactor {
    type AggregateId = String;
    type InstanceId = String;
    type Metadata = ();

    const KIND: &'static str = "all-events-reactor";

    fn instance_id(&self) -> &String {
        &self.source_id
    }

    fn filters<S>(source_id: &String) -> reactor::Filters<S, Self>
    where
        S: sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        reactor::Filters::new().events_for::<Inventory>(source_id)
    }
}

impl React<<Inventory as Aggregate>::Event> for AllEventsReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        _event: &<Inventory as Aggregate>::Event,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let count = Arc::clone(&self.count);
        async move {
            *count.lock().expect("lock") += 1;
            Ok(())
        }
    }
}

#[tokio::test]
async fn reactor_events_for_delivers_all_aggregate_events() {
    // `events_for` subscribes to the full projection-event sum type for a
    // specific aggregate instance — verify that historical events arrive and
    // are correctly decoded through `event::Decode`.
    let store = inmemory::Store::new();
    let repo = Repository::new(store);
    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "banana").await;

    let count = Arc::new(Mutex::new(0usize));
    let reactor = repo
        .react(AllEventsReactor {
            count: Arc::clone(&count),
            source_id: "inv1".to_string(),
        })
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();

    assert_eq!(
        *count.lock().expect("lock"),
        2,
        "events_for must deliver all historical events for the given aggregate instance"
    );
    reactor.stop().await.unwrap();
}

#[tokio::test]
async fn reactor_stops_cleanly_during_retry_sleep() {
    let store = inmemory::Store::new();
    let repo = Repository::new(store);

    // Start on an empty store so there are no historical events to process.
    let reactor = repo
        .react(AlwaysFailsReactor { fatal: false })
        .with_retry(RetryPolicy::exponential(
            Duration::from_millis(200),
            Duration::from_millis(200),
            None,
        ))
        .start()
        .await
        .unwrap();

    // A live event triggers the retry loop; the reactor will sleep 200 ms
    // between retries. Stopping before the sleep expires should interrupt it
    // cleanly (via the biased select! on stop_rx) and return Ok.
    add_item(&repo, "inv1", "apple").await;
    tokio::task::yield_now().await;

    let result = tokio::time::timeout(Duration::from_secs(5), reactor.stop()).await;
    assert!(
        result
            .expect("reactor.stop() must complete within timeout")
            .is_ok(),
        "stopping a retrying reactor should succeed, not propagate the retry error"
    );
}

/// Registers overlapping filters for two event types. The second handler fails
/// on its first attempt.
struct OverlappingReactor {
    seen: Arc<Mutex<Vec<&'static str>>>,
}

impl Reactor for OverlappingReactor {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "overlapping-reactor";

    fn instance_id(&self) -> &() {
        &()
    }

    fn filters<S>((): &()) -> reactor::Filters<S, Self>
    where
        S: sourcery::event::Store<Id = Self::AggregateId, Metadata = Self::Metadata>,
    {
        let id = "inv".to_string();
        reactor::Filters::new()
            .event::<ItemAdded>()
            .event_for::<Inventory, ItemAdded>(&id)
            .events_for::<Inventory>(&id)
    }
}

impl OverlappingReactor {
    /// Record a call, returning how many there have been.
    fn record(&self, handler: &'static str) -> usize {
        let mut seen = self.seen.lock().expect("seen lock poisoned");
        seen.push(handler);
        seen.len()
    }
}

impl React<ItemAdded> for OverlappingReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        _event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.record("event");
        std::future::ready(Ok(()))
    }
}

impl React<InventoryEvent> for OverlappingReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, Self::AggregateId, Self::Metadata>,
        _event: &InventoryEvent,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        std::future::ready(if self.record("enum") == 2 {
            Err(reactor::Failure::retry(std::io::Error::other(
                "first attempt",
            )))
        } else {
            Ok(())
        })
    }
}

#[tokio::test]
async fn overlapping_filters_run_and_retry_each_handler_separately() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv", "apple").await;
    let seen = Arc::new(Mutex::new(Vec::new()));

    let handle = repo
        .react(OverlappingReactor {
            seen: Arc::clone(&seen),
        })
        .start()
        .await
        .unwrap();
    handle.caught_up().await.unwrap();
    handle.stop().await.unwrap();

    // The retry repeats only the handler that failed.
    assert_eq!(*seen.lock().unwrap(), ["event", "enum", "enum"]);
}

/// Sends the name of every item to one URL.
#[derive(Reactor)]
#[reactor(kind = "webhook", events(ItemAdded))]
struct Webhook {
    #[reactor(instance_id)]
    url: &'static str,
    sent: Arc<Mutex<Vec<(&'static str, String)>>>,
}

impl React<ItemAdded> for Webhook {
    fn react(
        &self,
        _: EventContext<'_, String, ()>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.sent
            .lock()
            .unwrap()
            .push((self.url, event.name.clone()));
        std::future::ready(Ok(()))
    }
}

#[tokio::test]
async fn each_reactor_instance_has_its_own_progress() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = snapshot::inmemory::Store::<u64>::new();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let run = async |url| {
        let webhook = Webhook {
            url,
            sent: Arc::clone(&sent),
        };
        let reactor = repo
            .react(webhook)
            .with_checkpoints(checkpoints.clone(), snapshot::Policy::Always)
            .start()
            .await
            .unwrap();
        reactor.caught_up().await.unwrap();
        reactor.stop().await.unwrap();
    };

    add_item(&repo, "inv1", "apple").await;
    run("a").await;
    // "a" is past this event, but "b" isn't.
    run("b").await;
    add_item(&repo, "inv1", "pear").await;
    run("a").await;

    let sent = sent.lock().unwrap();
    let expected = [("a", "apple"), ("b", "apple"), ("a", "pear")];
    assert_eq!(*sent, expected.map(|(url, name)| (url, name.to_string())));
}

/// An event that `Inventory` doesn't list, as if it had been removed.
#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "item-removed")]
struct ItemRemoved;

/// Counts all of one inventory's events.
struct InventoryReactor(Arc<AtomicUsize>);

impl Reactor for InventoryReactor {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = "inventory-reactor";

    fn instance_id(&self) -> &() {
        &()
    }

    fn filters<S>((): &()) -> reactor::Filters<S, Self>
    where
        S: sourcery::event::Store<Id = String, Metadata = ()>,
    {
        reactor::Filters::new().events_for::<Inventory>(&"inv1".to_string())
    }
}

impl React<InventoryEvent> for InventoryReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, String, ()>,
        _event: &InventoryEvent,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.0.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(()))
    }
}

#[tokio::test]
async fn reactor_reports_an_event_the_aggregate_does_not_list() {
    let repo = Repository::new(inmemory::Store::new());
    add_item(&repo, "inv1", "apple").await;
    repo.inject_event(Inventory::KIND, &"inv1".to_string(), ItemRemoved, ())
        .await
        .unwrap();
    repo.seed_events::<Inventory>(
        &"inv1".to_string(),
        vec![
            ItemAdded {
                name: "pear".to_string(),
            }
            .into(),
        ],
    )
    .await
    .unwrap();

    let seen = Arc::new(AtomicUsize::new(0));
    let reactor = repo
        .react(InventoryReactor(Arc::clone(&seen)))
        .start()
        .await
        .unwrap();

    let error = failure_during_catch_up(reactor).await;
    assert!(
        matches!(&error, reactor::Error::Runner(subscription::Error::EventDecode(event::DecodeError::UnexpectedKind { kind, .. })) if kind == ItemRemoved::KIND),
        "{error}"
    );
    // It stops at the unlisted event, rather than moving past it.
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

/// Records the ID of each event it handles.
#[derive(Reactor)]
#[reactor(kind = "event-id-reactor", events(ItemAdded))]
struct EventIdReactor(Arc<Mutex<Vec<Uuid>>>);

impl React<ItemAdded> for EventIdReactor {
    fn react(
        &self,
        ctx: EventContext<'_, String, ()>,
        _event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.0.lock().unwrap().push(ctx.event_id);
        std::future::ready(Ok(()))
    }
}

#[tokio::test]
async fn redelivered_events_keep_their_id() {
    let repo = Repository::new(inmemory::Store::new());
    // Identical events, which only the ID can tell apart.
    add_item(&repo, "inv1", "apple").await;
    add_item(&repo, "inv1", "apple").await;

    let seen = Arc::new(Mutex::new(Vec::new()));
    for _ in 0..2 {
        // Without checkpoints, each run receives every event again.
        let reactor = repo
            .react(EventIdReactor(Arc::clone(&seen)))
            .start()
            .await
            .unwrap();
        reactor.caught_up().await.unwrap();
        reactor.stop().await.unwrap();
    }

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4);
    assert_ne!(seen[0], seen[1]);
    assert_eq!(seen[..2], seen[2..]);
}

/// A later version of [`RecordingReactor`], which also handles [`ItemRemoved`].
struct RecordingReactorV2(Arc<Mutex<Vec<String>>>);

impl Reactor for RecordingReactorV2 {
    type AggregateId = String;
    type InstanceId = ();
    type Metadata = ();

    const KIND: &'static str = RecordingReactor::KIND;

    fn instance_id(&self) -> &() {
        &()
    }

    fn filters<S>((): &()) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        reactor::Filters::new()
            .event::<ItemAdded>()
            .event::<ItemRemoved>()
    }
}

impl React<ItemAdded> for RecordingReactorV2 {
    fn react(
        &self,
        _: EventContext<'_, String, ()>,
        event: &ItemAdded,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.0.lock().unwrap().push(event.name.clone());
        std::future::ready(Ok(()))
    }
}

impl React<ItemRemoved> for RecordingReactorV2 {
    fn react(
        &self,
        _: EventContext<'_, String, ()>,
        _: &ItemRemoved,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        self.0.lock().unwrap().push("removed".to_string());
        std::future::ready(Ok(()))
    }
}

/// Starting again would repeat every side effect, so unlike a projection, a
/// reactor carries on from its checkpoint.
#[tokio::test]
async fn changing_a_reactors_events_keeps_its_checkpoint() {
    let repo = Repository::new(inmemory::Store::new());
    let checkpoints = snapshot::inmemory::Store::<u64>::new();
    let id = "bin1".to_string();

    repo.inject_event("bin", &id, ItemRemoved, ())
        .await
        .unwrap();
    add_item(&repo, "inv1", "old").await;
    let reactor = repo
        .react(RecordingReactor::new(Arc::default()))
        .with_checkpoints(checkpoints.clone(), snapshot::Policy::Always)
        .start()
        .await
        .unwrap();
    let token = repo.consistency_token().await.unwrap().unwrap();
    reactor.wait_for(token).await.unwrap();
    reactor.stop().await.unwrap();

    add_item(&repo, "inv1", "new").await;
    repo.inject_event("bin", &id, ItemRemoved, ())
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reactor = repo
        .react(RecordingReactorV2(Arc::clone(&seen)))
        .with_checkpoints(checkpoints, snapshot::Policy::Always)
        .start()
        .await
        .unwrap();
    let token = repo.consistency_token().await.unwrap().unwrap();
    reactor.wait_for(token).await.unwrap();
    reactor.stop().await.unwrap();

    assert_eq!(*seen.lock().unwrap(), ["new", "removed"]);
}
