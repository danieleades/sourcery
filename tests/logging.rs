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
    DomainEvent, EventContext, React, Reactor, Repository,
    event::{self, inmemory},
    reactor,
    test::RepositoryExt,
};
use tracing::{Event, Level, Metadata, Subscriber, field, span};

#[derive(Clone, Serialize, Deserialize, DomainEvent)]
#[event(kind = "added")]
struct Added {
    amount: i32,
}

const FAILURES: usize = 2;

/// Counts its attempts, and succeeds after [`FAILURES`].
#[derive(Default)]
struct FlakyReactor(AtomicUsize);

impl Reactor for FlakyReactor {
    type AggregateId = String;
    type Metadata = ();

    const KIND: &'static str = "flaky-reactor";

    fn filters<S>(&self) -> reactor::Filters<S, Self>
    where
        S: event::Store<Id = String, Metadata = ()>,
    {
        reactor::Filters::new().event::<Added>()
    }
}

impl React<Added> for FlakyReactor {
    fn react(
        &self,
        _ctx: EventContext<'_, String, ()>,
        _event: &Added,
    ) -> impl Future<Output = Result<(), reactor::Failure>> + Send {
        let attempts = self.0.fetch_add(1, Ordering::Relaxed);
        std::future::ready(if attempts < FAILURES {
            Err(reactor::Failure::retry(std::io::Error::other("no stamps")))
        } else {
            Ok(())
        })
    }
}

/// Collects warnings and errors logged on the current thread, which is where
/// these tests run their background tasks.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }

    fn event(&self, event: &Event<'_>) {
        struct Line(String);
        impl field::Visit for Line {
            fn record_debug(&mut self, field: &field::Field, value: &dyn fmt::Debug) {
                write!(self.0, "{field}={value:?};").unwrap();
            }
        }
        let mut line = Line(format!("{} ", event.metadata().level()));
        event.record(&mut line);
        self.0.lock().unwrap().push(line.0);
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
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
        .react(FlakyReactor::default())
        .with_retry(reactor::RetryPolicy::exponential(delay, delay, None))
        .start()
        .await
        .unwrap();
    reactor.caught_up().await.unwrap();
    reactor.stop().await.unwrap();

    let logged = log.take();
    assert_eq!(logged.len(), FAILURES, "{logged:?}");
    for (line, attempt) in logged.iter().zip(1..) {
        assert!(line.starts_with("WARN"), "{line}");
        assert!(line.contains("reaction failed"), "{line}");
        assert!(line.contains("no stamps"), "{line}");
        assert!(line.contains(FlakyReactor::KIND), "{line}");
        assert!(line.contains(&format!("attempt={attempt};")), "{line}");
    }
}
