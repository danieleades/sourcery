//! Tests for what is logged when a background task has a problem.

#![cfg(feature = "test-util")]

use std::{
    fmt::{self, Write},
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sourcery::{
    ApplyProjection, DomainEvent, EventContext, Projection, React, Reactor, Repository,
    event::{self, inmemory},
    reactor,
    snapshot::{self, Snapshot},
    test::RepositoryExt,
};
use tracing::{Event, Instrument as _, Level, Metadata, Subscriber, field, span};

#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "added")]
struct Added {
    amount: i32,
}

const FAILURES: usize = 2;

/// Counts its attempts, and succeeds after [`FAILURES`].
#[derive(Reactor)]
#[reactor(kind = "flaky-reactor", events(Added))]
struct FlakyReactor {
    #[reactor(instance_id)]
    name: &'static str,
    attempts: AtomicUsize,
}

impl FlakyReactor {
    const fn new() -> Self {
        Self {
            name: "stamps",
            attempts: AtomicUsize::new(0),
        }
    }
}

impl React<Added> for FlakyReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, String, ()>,
        _event: &Added,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let attempts = self.attempts.fetch_add(1, Ordering::Relaxed);
        std::future::ready(if attempts < FAILURES {
            Err(reactor::Failure::retry(std::io::Error::other("no stamps")))
        } else {
            Ok(())
        })
    }
}

struct Span {
    fields: String,
    /// It closes when this gets to zero.
    handles: usize,
}

#[derive(Default)]
struct State {
    lines: Vec<String>,
    /// Every span so far, where a span's ID is its index plus one.
    spans: Vec<Span>,
    entered: Vec<span::Id>,
}

/// Collects warnings and errors logged on the current thread, which is where
/// these tests run their background tasks. Each line starts with its spans.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<State>>);

impl Log {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().lines)
    }

    /// The fields of every span that hasn't closed yet.
    fn open_spans(&self) -> Vec<String> {
        let spans = &self.0.lock().unwrap().spans;
        let open = spans.iter().filter(|span| span.handles > 0);
        open.map(|span| span.fields.clone()).collect()
    }

    fn change_handles(&self, id: &span::Id, change: impl FnOnce(&mut usize)) {
        let index = usize::try_from(id.into_u64()).unwrap() - 1;
        change(&mut self.0.lock().unwrap().spans[index].handles);
    }
}

struct Fields(String);

impl field::Visit for Fields {
    fn record_debug(&mut self, field: &field::Field, value: &dyn fmt::Debug) {
        write!(self.0, "{field}={value:?};").unwrap();
    }
}

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }

    fn event(&self, event: &Event<'_>) {
        let mut state = self.0.lock().unwrap();
        let mut line = Fields(String::new());
        for id in &state.entered {
            let index = usize::try_from(id.into_u64()).unwrap() - 1;
            line.0.push_str(&state.spans[index].fields);
        }
        write!(line.0, "{} ", event.metadata().level()).unwrap();
        event.record(&mut line);
        state.lines.push(line.0);
    }

    fn new_span(&self, attributes: &span::Attributes<'_>) -> span::Id {
        let mut span = Fields(format!("{}: ", attributes.metadata().name()));
        attributes.record(&mut span);
        let mut state = self.0.lock().unwrap();
        state.spans.push(Span {
            fields: span.0,
            handles: 1,
        });
        span::Id::from_u64(state.spans.len() as u64)
    }

    fn clone_span(&self, id: &span::Id) -> span::Id {
        self.change_handles(id, |handles| *handles += 1);
        id.clone()
    }

    fn try_close(&self, id: span::Id) -> bool {
        self.change_handles(&id, |handles| *handles -= 1);
        false
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn enter(&self, id: &span::Id) {
        self.0.lock().unwrap().entered.push(id.clone());
    }

    fn exit(&self, _: &span::Id) {
        self.0.lock().unwrap().entered.pop();
    }
}

fn assert_contains(line: &str, parts: &[&str]) {
    for part in parts {
        assert!(line.contains(part), "`{part}` is missing from `{line}`");
    }
}

/// A reactor that keeps retrying is still running, so this is the only sign.
#[tokio::test]
async fn each_failed_reaction_is_logged() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    repo.inject_event("account", &"a".to_string(), Added { amount: 1 }, ())
        .await
        .unwrap();

    let delay = Duration::from_millis(1);
    let reactor = repo
        .react(FlakyReactor::new())
        .with_retry(reactor::RetryPolicy::exponential(delay, delay, None))
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();
    reactor.stop().await.unwrap();

    let logged = log.take();
    assert_eq!(logged.len(), FAILURES, "{logged:?}");
    for (line, attempt) in logged.iter().zip(1..) {
        let attempt = format!("attempt={attempt};");
        assert_contains(
            line,
            &[
                "reactor: ",
                FlakyReactor::KIND,
                "event_id=",
                "WARN",
                "reaction failed",
                "no stamps",
                &attempt,
            ],
        );
    }
}

/// Logs something itself, and always fails.
#[derive(Reactor)]
#[reactor(kind = "stuck-reactor", events(Added))]
struct StuckReactor;

impl React<Added> for StuckReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, String, ()>,
        _event: &Added,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        tracing::warn!("looking for stamps");
        let error = std::io::Error::other("no stamps");
        std::future::ready(Err(reactor::Failure::retry(error)))
    }
}

/// OpenTelemetry only receives a span when it closes, so a span that is as long
/// as the reactor's life, or as a retry that goes on for ever, would hide what
/// is happening.
#[tokio::test]
async fn no_span_is_open_while_waiting() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let subscription = repo.subscribe::<Total>(()).start().await.unwrap();
    let idle = repo.react(FlakyReactor::new()).start().await.unwrap();
    idle.caught_up().await.unwrap();
    assert_eq!(log.open_spans(), [""; 0]);

    repo.inject_event("account", &"a".to_string(), Added { amount: 1 }, ())
        .await
        .unwrap();
    let delay = Duration::from_secs(60);
    let stuck = repo
        .react(StuckReactor)
        .with_retry(reactor::RetryPolicy::exponential(delay, delay, None))
        .start()
        .await
        .unwrap();
    let waited = tokio::time::timeout(Duration::from_millis(100), stuck.caught_up()).await;
    assert!(waited.is_err(), "it must still be retrying");
    assert_eq!(log.open_spans(), [""; 0]);

    // What `react` logs is in the same span as the failure.
    let logged = log.take();
    let logged: Vec<_> = logged
        .iter()
        .filter(|line| line.contains(StuckReactor::KIND))
        .collect();
    let [from_react, failure] = logged[..] else {
        panic!("expected two lines, got {logged:?}");
    };
    assert_contains(
        from_react,
        &["reactor: ", "event_id=", "looking for stamps"],
    );
    assert_contains(failure, &["reactor: ", "event_id=", "reaction failed"]);

    stuck.stop().await.unwrap();
    idle.stop().await.unwrap();
    subscription.stop().await.unwrap();
    assert_eq!(log.open_spans(), [""; 0]);
}

/// Saved as the same kind as [`Added`], but can't be read back as one.
#[derive(Serialize)]
struct Malformed;

impl event::Kind for Malformed {
    fn kind(&self) -> &'static str {
        Added::KIND
    }
}

#[derive(Clone, Default, Projection)]
#[projection(kind = "total", events(Added))]
struct Total(i32);

impl ApplyProjection<Added> for Total {
    fn apply_projection(&mut self, _ctx: EventContext<'_, String, ()>, event: &Added) {
        self.0 += event.amount;
    }
}

const TIMEOUT: Duration = Duration::from_secs(5);

/// The failure is logged once, whether it happens while catching up or later,
/// and whether or not anything returns it.
#[tokio::test]
async fn a_failed_reactor_is_logged_once() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let id = "a".to_string();

    for catching_up in [true, false] {
        let repo = Repository::new(inmemory::Store::<String, ()>::new());
        if catching_up {
            repo.inject_event("account", &id, Malformed, ())
                .await
                .unwrap();
        }
        let reactor = repo.react(FlakyReactor::new()).start().await.unwrap();
        if !catching_up {
            repo.inject_event("account", &id, Malformed, ())
                .await
                .unwrap();
        }
        tokio::time::timeout(TIMEOUT, reactor.stopped())
            .await
            .unwrap();
        assert!(reactor.stop().await.is_err());

        let logged = log.take();
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert_contains(
            &logged[0],
            &[
                "reactor: ",
                FlakyReactor::KIND,
                "id=\"stamps\"",
                "event_id=",
                "ERROR",
                "failed to decode event",
            ],
        );
    }
}

#[tokio::test]
async fn a_failed_subscription_is_logged_once() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let id = "a".to_string();

    for catching_up in [true, false] {
        let repo = Repository::new(inmemory::Store::<String, ()>::new());
        if catching_up {
            repo.inject_event("account", &id, Malformed, ())
                .await
                .unwrap();
            assert!(repo.subscribe::<Total>(()).start().await.is_err());
        } else {
            let subscription = repo.subscribe::<Total>(()).start().await.unwrap();
            repo.inject_event("account", &id, Malformed, ())
                .await
                .unwrap();
            tokio::time::timeout(TIMEOUT, subscription.stopped())
                .await
                .unwrap();
            assert!(subscription.stop().await.is_err());
        }

        let logged = log.take();
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert_contains(
            &logged[0],
            &[
                "subscription: ",
                Total::KIND,
                "id=()",
                "event_id=",
                "ERROR",
                "failed to decode event",
            ],
        );
    }
}

/// Otherwise a span around, say, a web request would stay open for as long as
/// the subscription that it started.
#[tokio::test]
async fn background_tasks_are_not_part_of_the_callers_span() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "a".to_string();
    repo.inject_event("account", &id, Malformed, ())
        .await
        .unwrap();

    let request = tracing::error_span!("request");
    let started = repo.subscribe::<Total>(()).start().instrument(request);
    assert!(started.await.is_err());

    let logged = log.take();
    assert!(logged[0].starts_with("subscription: "), "{logged:?}");
}

/// Can't be saved to.
struct ReadOnlyCheckpoints;

impl snapshot::Store<&'static str> for ReadOnlyCheckpoints {
    type Error = std::io::Error;
    type Position = u64;

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "the explicit Future form would make the Send bound depend on T; \
                  revisit after https://github.com/rust-lang/rust/issues/109417"
    )]
    async fn load<T>(
        &self,
        _kind: &str,
        _id: &&'static str,
    ) -> Result<Option<Snapshot<u64, T>>, std::io::Error>
    where
        T: serde::de::DeserializeOwned,
    {
        Ok(None)
    }

    fn save<T>(
        &self,
        _kind: &str,
        _id: &&'static str,
        _snapshot: Snapshot<u64, T>,
    ) -> impl Future<Output = Result<(), std::io::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Err(std::io::Error::other("read-only")))
    }
}

/// Only the first error is returned, so the second one has to be logged.
#[tokio::test]
async fn progress_that_a_failed_reactor_cannot_save_is_logged() {
    let log = Log::default();
    let _guard = tracing::subscriber::set_default(log.clone());
    let repo = Repository::new(inmemory::Store::<String, ()>::new());
    let id = "a".to_string();
    repo.inject_event("account", &id, Added { amount: 1 }, ())
        .await
        .unwrap();
    repo.inject_event("account", &id, Malformed, ())
        .await
        .unwrap();

    let reactor = FlakyReactor::new();
    reactor.attempts.store(FAILURES, Ordering::Relaxed);
    let reactor = repo
        .react(reactor)
        .with_checkpoints(ReadOnlyCheckpoints, snapshot::Policy::Every(100))
        .start()
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, reactor.stopped())
        .await
        .unwrap();
    assert!(reactor.stop().await.is_err());

    let logged = log.take();
    let [save, failure] = &logged[..] else {
        panic!("expected two lines, got {logged:?}");
    };
    assert_contains(save, &["reactor: ", "event_id=", "WARN", "read-only"]);
    let parts = ["reactor: ", "event_id=", "ERROR", "failed to decode event"];
    assert_contains(failure, &parts);
}
