//! Push-based subscriptions for the `PostgreSQL` event store.
//!
//! Events are delivered in the order of their position. Transactions can commit
//! in a different order, so an event is held back for as long as an earlier one
//! might still appear.
//!
//! `LISTEN/NOTIFY` only makes delivery faster. Subscriptions also check
//! regularly, because notifications can be lost, and there is none when a
//! transaction that held back events is rolled back.

// The module `boundary` explains how to tell which events are final.

use std::{fmt::Display, str::FromStr, sync::Arc, time::Duration};

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use sourcery_core::{
    event,
    subscription::{self, Checkpointed, Delivery},
};
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder};

pub use crate::wakeup::NOTIFY_CHANNEL;
use crate::{
    Error, Store,
    boundary::{Boundary, Observation},
    row_to_stored_event,
};

/// First wait between attempts while the database is unavailable. It doubles
/// each time, up to [`MAX_RETRY_DELAY`].
const RETRY_DELAY: Duration = Duration::from_millis(50);

/// Longest wait between attempts while the database is unavailable.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Maximum rows drained per query while catching up.
const BATCH_LIMIT: usize = 1024;

/// Longest wait between attempts to find a settled checkpoint, which makes 75
/// ms in total.
const MAX_SETTLE_DELAY: Duration = Duration::from_millis(40);

/// Marks how far a subscription has got.
///
/// It is the position of an event. It has a type of its own so that it can't be
/// mixed up with the version of a stream: only a checkpoint is safe to resume
/// from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Checkpoint(pub(crate) i64);

/// Append the filter match clause: an `OR` of per-filter predicates, wrapped in
/// parentheses. An empty filter set matches nothing (`false`), and an event
/// matched by several filters is still selected once.
pub(crate) fn push_filter_predicate<Id: Display>(
    qb: &mut QueryBuilder<Postgres>,
    filters: &[event::Filter<Id, i64>],
) {
    qb.push("(");
    if filters.is_empty() {
        qb.push("false");
    }
    for (i, filter) in filters.iter().enumerate() {
        if i > 0 {
            qb.push(" OR ");
        }
        qb.push("(TRUE");
        if let Some(kind) = &filter.event_kind {
            qb.push(" AND event_kind = ").push_bind(kind.as_str());
        }
        if let Some(kind) = &filter.aggregate_kind {
            qb.push(" AND aggregate_kind = ").push_bind(kind.as_str());
        }
        if let Some(id) = &filter.aggregate_id {
            qb.push(" AND aggregate_id = ").push_bind(id.to_string());
        }
        if let Some(after) = filter.after_position {
            qb.push(" AND position > ").push_bind(after);
        }
        qb.push(")");
    }
    qb.push(")");
}

/// Select the events that match `filters` after a checkpoint, leaving room for
/// more conditions and the order.
fn select_after<Id: Display>(
    from: Option<Checkpoint>,
    filters: &[event::Filter<Id, i64>],
) -> QueryBuilder<Postgres> {
    let mut qb = QueryBuilder::new(
        "SELECT event_id, aggregate_kind, aggregate_id, event_kind, position, data, metadata FROM \
         es_events WHERE ",
    );
    push_filter_predicate(&mut qb, filters);
    if let Some(from) = from {
        qb.push(" AND position > ").push_bind(from.0);
    }
    qb
}

/// Whether an error comes from the database being busy or unreachable, rather
/// than from the query or its data.
fn is_transient(error: &Error) -> bool {
    let Error::Database(error) = error else {
        return false;
    };
    match error {
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::WorkerCrashed => true,
        // Connection failure, transaction rollback, insufficient resources, and
        // operator intervention (including restarts and statement timeouts).
        sqlx::Error::Database(error) => error.code().is_some_and(|code| {
            ["08", "40", "53", "57"]
                .iter()
                .any(|class| code.starts_with(class))
        }),
        _ => false,
    }
}

async fn is_replica(connection: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_is_in_recovery()")
        .fetch_one(connection)
        .await
}

type Event<Id, M> = event::Envelope<Id, i64, serde_json::Value, M>;

/// Reads the events of one subscription.
struct Reader<Id> {
    pool: PgPool,
    filters: Vec<event::Filter<Id, i64>>,
    /// How far the subscription has got.
    cursor: Option<Checkpoint>,
    boundary: Boundary,
    /// Whether any read has succeeded yet.
    has_started: bool,
}

impl<Id> Reader<Id>
where
    Id: Display + FromStr + Sync,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
{
    /// Read the next events that are final. If there are fewer than
    /// [`BATCH_LIMIT`], those are all of them.
    async fn read<M: serde::de::DeserializeOwned>(&mut self) -> Result<Vec<Event<Id, M>>, Error> {
        // The pool could give the next connection to another server.
        let mut connection = self.pool.acquire().await?;
        let observation = Observation::read(&mut connection).await?;
        self.boundary.update(observation);
        self.has_started = true;

        match self.boundary.settled() {
            Some(settled) if self.cursor < Some(settled) => {
                self.load_batch(&mut connection, settled).await
            }
            _ => Ok(Vec::new()),
        }
    }

    async fn load_batch<M: serde::de::DeserializeOwned>(
        &self,
        connection: &mut PgConnection,
        settled: Checkpoint,
    ) -> Result<Vec<Event<Id, M>>, Error> {
        let mut query = select_after(self.cursor, &self.filters);
        query.push(" AND position <= ").push_bind(settled.0);
        query
            .push(" ORDER BY position LIMIT ")
            .push_bind(i64::try_from(BATCH_LIMIT).expect("BATCH_LIMIT fits in i64"));

        let rows = query.build().fetch_all(connection).await?;
        rows.iter().map(row_to_stored_event).collect()
    }

    /// Like [`read`](Self::read), but keep trying while the database is
    /// unavailable.
    ///
    /// A subscription must outlive an outage: it holds its place in the stream,
    /// so it can carry on exactly where it left off.
    async fn read_with_retries<M: serde::de::DeserializeOwned>(
        &mut self,
    ) -> Result<Vec<Event<Id, M>>, Error> {
        let mut delay = RETRY_DELAY;
        loop {
            match self.read().await {
                Err(error) if self.can_retry(&error) => {
                    tracing::warn!(%error, ?delay, "subscription interrupted; will retry");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX_RETRY_DELAY);
                }
                result => return result,
            }
        }
    }

    fn can_retry(&self, error: &Error) -> bool {
        match error {
            // During a failover, the server can be a replica for a while. But
            // if it is one from the start, that's a mistake.
            Error::ReadReplica => self.has_started,
            error => is_transient(error),
        }
    }
}

impl<Id, M> subscription::Store for Store<Id, M>
where
    Id: Clone + PartialEq + Send + Sync + 'static + Display + FromStr,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + 'static,
{
    fn subscribe(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        from: Option<Self::Checkpoint>,
    ) -> impl Stream<Item = Result<Delivery<Self>, Self::Error>> + Send + '_ {
        let wakeups = Arc::clone(&self.wakeups);
        let mut reader = Reader {
            pool: self.pool.clone(),
            filters: filters.to_vec(),
            cursor: from,
            boundary: Boundary::default(),
            has_started: false,
        };

        async_stream::try_stream! {
            let mut wakeups = wakeups.subscribe();
            loop {
                let events = reader.read_with_retries().await?;
                let has_more = events.len() == BATCH_LIMIT;
                for event in events {
                    let checkpoint = Checkpoint(event.position);
                    reader.cursor = Some(checkpoint);
                    yield Delivery::Event(Checkpointed { checkpoint, event });
                }
                if has_more {
                    continue;
                }

                // The rest of the final events don't match the filters.
                if let Some(settled) = reader.boundary.settled()
                    && reader.cursor < Some(settled)
                {
                    reader.cursor = Some(settled);
                    yield Delivery::Frontier(settled);
                }

                tokio::select! {
                    Ok(()) = wakeups.changed() => {}
                    () = tokio::time::sleep(reader.boundary.next_check()) => {}
                }
            }
        }
    }

    async fn frontier(&self) -> Result<Option<Self::Checkpoint>, Self::Error> {
        let mut boundary = Boundary::default();
        loop {
            // Don't hold the connection while waiting.
            let mut connection = self.pool.acquire().await?;
            let observation = match Observation::read(&mut connection).await {
                // Loading from a replica is fine, but it can't tell what is
                // final.
                Err(Error::ReadReplica) => return Ok(None),
                observation => observation?,
            };
            drop(connection);
            boundary.update(observation);
            // The library's own writers take a few milliseconds. Others could
            // take any time, and aren't worth waiting for.
            let settled = boundary.settled();
            if settled.is_some() || boundary.next_check() > MAX_SETTLE_DELAY {
                return Ok(settled);
            }
            tokio::time::sleep(boundary.next_check()).await;
        }
    }

    fn load_range(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        after: Option<&Self::Checkpoint>,
        up_to: Option<&Self::Checkpoint>,
    ) -> impl Stream<Item = Result<Event<Id, M>, Self::Error>> + Send {
        let mut query = select_after(after.copied(), filters);
        if let Some(up_to) = up_to {
            query.push(" AND position <= ").push_bind(up_to.0);
        }
        query.push(" ORDER BY position");
        let needs_primary = up_to.is_some();

        // Planned each time, as in `load_events`.
        async_stream::try_stream! {
            let mut connection = self.pool.acquire().await?;
            // A replica may not have received every event up to a frontier.
            if needs_primary && is_replica(&mut connection).await? {
                Err(Error::ReadReplica)?;
            }
            for await row in query.build().persistent(false).fetch(&mut *connection) {
                yield row_to_stored_event(&row?)?;
            }
        }
    }

    async fn latest_matching_checkpoint(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
    ) -> Result<Option<Self::Checkpoint>, Self::Error> {
        // Not `max(position)`, which would read every match.
        let mut qb = QueryBuilder::<Postgres>::new("SELECT position FROM es_events WHERE ");
        push_filter_predicate(&mut qb, filters);
        qb.push(" ORDER BY position DESC LIMIT 1");
        let latest = qb.build_query_scalar().fetch_optional(&self.pool).await?;
        Ok(latest.map(Checkpoint))
    }

    async fn latest_checkpoint(&self) -> Result<Option<Self::Checkpoint>, Self::Error> {
        // This doesn't have to be settled yet. It includes what the caller has
        // just written, and subscriptions reach it once it is.
        let latest: Option<i64> = sqlx::query_scalar("SELECT max(position) FROM es_events")
            .fetch_one(&self.pool)
            .await?;
        Ok(latest.map(Checkpoint))
    }
}
