//! Tests for what is logged when a background task has a problem.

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
    ApplyProjection, DomainEvent, EventContext, Projection, React, Reactor, Repository,
    event::{self, inmemory},
    reactor,
    snapshot::{self, Snapshot},
    test::RepositoryExt,
};
use tracing::{Instrument as _, Level, subscriber::DefaultGuard};
use tracing_subscriber::fmt::format::FmtSpan;

#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "added")]
struct Added {
    amount: i32,
}

/// Saved as the same kind as [`Added`], but can't be read back as one.
#[derive(Serialize)]
struct Malformed;

impl event::Kind for Malformed {
    fn kind(&self) -> &'static str {
        Added::KIND
    }
}

const FAILURES: usize = 3;

/// Counts its attempts, and succeeds after [`FAILURES`].
#[derive(Default, Reactor)]
#[reactor(kind = "flaky-reactor", events(Added))]
struct FlakyReactor {
    #[reactor(instance_id)]
    name: String,
    attempts: AtomicUsize,
}

impl React<Added> for FlakyReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, String, ()>,
        _event: &Added,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let attempts = self.attempts.fetch_add(1, Ordering::Relaxed);
        std::future::ready(if attempts < FAILURES {
            tracing::warn!("looking for stamps");
            Err(reactor::Failure::retry(io::Error::other("no stamps")))
        } else {
            Ok(())
        })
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

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Collects warnings and errors logged on the current thread, which is where
/// these tests run their background tasks.
struct Log {
    buffer: Buffer,
    _guard: DefaultGuard,
}

impl Log {
    /// `spans` adds a line whenever a span opens or closes, for example.
    fn start(spans: FmtSpan) -> Self {
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(Level::WARN)
            .with_span_events(spans)
            .with_target(false)
            .without_time()
            .finish();
        Self {
            buffer,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }

    fn take(&self) -> Vec<String> {
        let logged = std::mem::take(&mut *self.buffer.0.lock().unwrap());
        let logged = String::from_utf8(logged).unwrap();
        logged.lines().map(|line| line.trim().to_owned()).collect()
    }
}

fn assert_contains(line: &str, parts: &[&str]) {
    for part in parts {
        assert!(line.contains(part), "`{part}` is missing from `{line}`");
    }
}

type Repo = Repository<inmemory::Store<String, ()>>;

async fn inject(repo: &Repo, event: impl event::Kind + Serialize + Send + Sync) {
    let id = "a".to_string();
    repo.inject_event("account", &id, event, ()).await.unwrap();
}

const TIMEOUT: Duration = Duration::from_secs(5);

/// A reactor that keeps retrying is still running, so this is the only sign.
#[tokio::test]
async fn each_failed_reaction_is_logged() {
    let log = Log::start(FmtSpan::NONE);
    let repo = Repo::new(inmemory::Store::new());
    inject(&repo, Added { amount: 1 }).await;

    let delay = Duration::from_millis(1);
    let retries = Some(FAILURES - 1);
    let reactor = repo
        .react(FlakyReactor::default())
        .with_retry(reactor::RetryPolicy::exponential(delay, delay, retries))
        .start()
        .await
        .unwrap();
    let stopped = tokio::time::timeout(TIMEOUT, reactor.stopped());
    stopped.await.unwrap();
    assert!(reactor.stop().await.is_err());

    let logged = log.take();
    assert_eq!(logged.len(), 2 * FAILURES + 1, "{logged:?}");
    let span = "reactor{kind=\"flaky-reactor\" id=\"\" event_id=";
    for from_react in logged.iter().step_by(2).take(FAILURES) {
        assert_contains(from_react, &["WARN", span, "looking for stamps"]);
    }
    assert_contains(&logged[1], &["WARN", span, "no stamps", "attempt=1"]);
    assert_contains(&logged[3], &["WARN", span, "no stamps", "attempt=2"]);
    // OpenTelemetry marks a span as failed if it has an error.
    assert_contains(&logged[5], &["ERROR", span, "no stamps"]);
    assert_contains(&logged[6], &["ERROR reactor{", "stopped", "no stamps"]);
}

/// OpenTelemetry only receives a span when it closes, so a span that is as long
/// as the reactor's life, or as a retry that goes on for ever, would hide what
/// is happening.
#[tokio::test]
async fn no_span_is_open_while_waiting() {
    let log = Log::start(FmtSpan::NEW | FmtSpan::CLOSE);
    let repo = Repo::new(inmemory::Store::new());
    inject(&repo, Added { amount: 1 }).await;
    let subscription = repo.subscribe::<Total>(()).start().await.unwrap();
    let delay = Duration::from_secs(60);
    let reactor = repo
        .react(FlakyReactor::default())
        .with_retry(reactor::RetryPolicy::exponential(delay, delay, None))
        .start()
        .await
        .unwrap();
    let waited = tokio::time::timeout(Duration::from_millis(100), reactor.caught_up()).await;
    assert!(waited.is_err(), "it must still be retrying");

    let logged = log.take();
    assert!(logged.iter().any(|line| line.contains("reaction failed")));
    let count = |end: &str| logged.iter().filter(|line| line.ends_with(end)).count();
    assert!(count(": new") > 0, "{logged:?}");
    assert_eq!(count(": new"), count(": close"), "{logged:?}");

    reactor.stop().await.unwrap();
    subscription.stop().await.unwrap();
}

/// Whether it happens while catching up or later, and whether or not anything
/// returns it.
#[tokio::test]
async fn a_failure_is_logged() {
    let log = Log::start(FmtSpan::NONE);

    for catching_up in [true, false] {
        let repo = Repo::new(inmemory::Store::new());
        if catching_up {
            inject(&repo, Malformed).await;
        }
        let reactor = repo.react(FlakyReactor::default()).start().await.unwrap();
        // The background task isn't part of the caller's span, which would
        // otherwise stay open for as long as the subscription.
        let request = tracing::error_span!("request");
        let subscription = repo.subscribe::<Total>(()).start().instrument(request);
        let subscription = subscription.await;
        assert_eq!(subscription.is_err(), catching_up);
        if !catching_up {
            inject(&repo, Malformed).await;
        }

        let stopped = tokio::time::timeout(TIMEOUT, reactor.stopped());
        stopped.await.unwrap();
        assert!(reactor.stop().await.is_err());
        if let Ok(subscription) = subscription {
            let stopped = tokio::time::timeout(TIMEOUT, subscription.stopped());
            stopped.await.unwrap();
            assert!(subscription.stop().await.is_err());
        }

        let logged = log.take();
        assert_eq!(logged.len(), 4, "{logged:?}");
        for span in [
            "ERROR reactor{kind=\"flaky-reactor\" id=\"\"",
            "ERROR subscription{kind=\"total\" id=()",
        ] {
            let lines: Vec<_> = logged.iter().filter(|l| l.starts_with(span)).collect();
            let [failure, stopped] = lines[..] else {
                panic!("expected two lines for `{span}`, got {logged:?}");
            };
            let error = "failed to decode event";
            assert_contains(failure, &["event_id=", "failed to handle event", error]);
            assert_contains(stopped, &["}: stopped because of an error", error]);
        }
    }
}

/// Can't be saved to.
struct ReadOnlyCheckpoints;

impl snapshot::Store<String> for ReadOnlyCheckpoints {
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
        _id: &String,
    ) -> Result<Option<Snapshot<u64, T>>, io::Error>
    where
        T: serde::de::DeserializeOwned,
    {
        Ok(None)
    }

    fn save<T>(
        &self,
        _kind: &str,
        _id: &String,
        _snapshot: Snapshot<u64, T>,
    ) -> impl Future<Output = Result<(), io::Error>> + Send
    where
        T: Serialize + Send,
    {
        std::future::ready(Err(io::Error::other("read-only")))
    }
}

/// Only the first error is returned, so the second one has to be logged.
#[tokio::test]
async fn progress_that_a_failed_reactor_cannot_save_is_logged() {
    let log = Log::start(FmtSpan::NONE);
    let repo = Repo::new(inmemory::Store::new());
    inject(&repo, Added { amount: 1 }).await;
    inject(&repo, Malformed).await;

    let reactor = FlakyReactor::default();
    reactor.attempts.store(FAILURES, Ordering::Relaxed);
    let reactor = repo
        .react(reactor)
        .with_checkpoints(ReadOnlyCheckpoints, snapshot::Policy::Every(100))
        .start()
        .await
        .unwrap();
    let stopped = tokio::time::timeout(TIMEOUT, reactor.stopped());
    stopped.await.unwrap();
    assert!(reactor.stop().await.is_err());

    let logged = log.take();
    let [failure, save, stopped] = &logged[..] else {
        panic!("expected three lines, got {logged:?}");
    };
    assert_contains(failure, &["ERROR reactor{", "failed to decode event"]);
    assert_contains(save, &["WARN reactor{", "read-only"]);
    assert_contains(stopped, &["ERROR reactor{", "failed to decode event"]);
}
