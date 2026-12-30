//! Push-based subscriptions for the `PostgreSQL` event store.
//!
//! # The problem
//!
//! A `BIGSERIAL` position is assigned when a row is *inserted* but only becomes
//! visible when its transaction *commits*. Under concurrent writers those two
//! orders diverge: a transaction can reserve a low position, run for a while,
//! and commit *after* a higher-positioned transaction. A naive subscriber that
//! tracks "highest position seen" would step over the lower position forever —
//! and the gap is invisible, because uncommitted rows don't appear in queries.
//!
//! # The fix: transaction-id high-water-mark
//!
//! Every event is stamped with the writing transaction's id
//! (`xid BIGINT DEFAULT pg_current_xact_id()::text::bigint`). A subscriber
//! reads `pg_snapshot_xmin(pg_current_snapshot())` — the oldest transaction
//! still running — and delivers only events whose `xid` is **below** it.
//! Everything below `xmin` is settled forever, so it can never sprout a
//! lower-positioned sibling. Events at or above `xmin` are withheld until the
//! snapshot advances.
//!
//! Delivery is ordered by `(xid, position)` and the cursor is the
//! [`Watermark`] of the last delivered event. Because we never deliver a
//! transaction until its `xid < xmin`, and `xmin` only advances, every
//! subsequently delivered event has a strictly greater `xid` than anything
//! delivered before — so delivery is gap-free and strictly increasing in
//! `(xid, position)`, exactly what [`subscription::Store`] requires.
//!
//! `LISTEN/NOTIFY` provides low-latency wake-ups; a periodic poll is the
//! correctness safety-net, because a rolled-back oldest transaction advances
//! `xmin` without emitting a notification, and notifications are best-effort.

use std::{fmt::Display, str::FromStr, sync::Arc, time::Duration};

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use sourcery_core::{
    event,
    subscription::{self, Checkpointed, Delivery},
};
use sqlx::{PgPool, Postgres, QueryBuilder, Row};

pub use crate::wakeup::NOTIFY_CHANNEL;
use crate::{Error, Store};

/// How often a subscriber re-polls when no notification arrives. This is the
/// safety-net that releases events gated behind a transaction that rolled back
/// (a rollback advances `xmin` without firing a notification).
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Longest wait between attempts while the database is unavailable.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Maximum rows drained per query while catching up.
const BATCH_LIMIT: usize = 1024;

/// A result row: the writing transaction id paired with the decoded event.
type EventRow<Id, M> = (i64, event::Envelope<Id, i64, serde_json::Value, M>);

/// Commit-ordered subscription cursor: `(xid, position)`, lexicographically
/// ordered (the `xid` field first, so derived `Ord` gives the right order).
///
/// `xid` is the writing transaction's id; `position` breaks ties between
/// events written by the same transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Watermark {
    /// Writing transaction id (`pg_current_xact_id()`), stored as `BIGINT`.
    pub xid: i64,
    /// Global event position (`BIGSERIAL`).
    pub position: i64,
}

impl From<[i64; 2]> for Watermark {
    fn from([xid, position]: [i64; 2]) -> Self {
        Self { xid, position }
    }
}

impl From<Watermark> for [i64; 2] {
    fn from(Watermark { xid, position }: Watermark) -> Self {
        [xid, position]
    }
}

impl Watermark {
    /// Sorts before every event.
    const START: Self = Self {
        xid: 0,
        position: 0,
    };

    /// Sorts after every event of the transactions before `xid`, and before
    /// every other event.
    fn last_before(xid: i64) -> Option<Self> {
        Some(Self {
            xid: xid.checked_sub(1)?,
            position: i64::MAX,
        })
    }
}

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
    from: Option<&Watermark>,
    filters: &[event::Filter<Id, i64>],
) -> QueryBuilder<Postgres> {
    let from = from.copied().unwrap_or(Watermark::START);
    let mut qb = QueryBuilder::new(
        "SELECT event_id, aggregate_kind, aggregate_id, event_kind, position, xid, data, metadata \
         FROM es_events WHERE (xid, position) > (",
    );
    qb.push_bind(from.xid)
        .push(", ")
        .push_bind(from.position)
        .push(") AND ");
    push_filter_predicate(&mut qb, filters);
    qb
}

/// Build an [`event::Envelope`] and its `xid` from a result row.
fn row_to_event<Id, M>(row: &sqlx::postgres::PgRow) -> Result<EventRow<Id, M>, Error>
where
    Id: FromStr,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: serde::de::DeserializeOwned,
{
    let xid: i64 = row.try_get("xid")?;
    Ok((xid, crate::row_to_stored_event::<Id, M>(row)?))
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

/// Run a read, retrying with increasing delays for as long as the database is
/// unavailable. Any other error is returned.
///
/// A subscription must outlive an outage: it holds its place in the stream, so
/// it can carry on exactly where it left off.
async fn retry<T, F>(mut read: impl FnMut() -> F) -> Result<T, Error>
where
    F: Future<Output = Result<T, Error>>,
{
    let mut delay = Duration::from_millis(50);
    loop {
        match read().await {
            Err(error) if is_transient(&error) => {
                tracing::warn!(%error, ?delay, "database unavailable; subscription will retry");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(MAX_RETRY_DELAY);
            }
            result => return result,
        }
    }
}

/// The current stability boundary: `pg_snapshot_xmin` of a fresh snapshot.
///
/// Every transaction with `xid < xmin` is settled forever, so its events can
/// never be undercut by a lower-positioned in-flight sibling. Captured once per
/// drain cycle and shared by [`load_stable_batch`] and the frontier derivation
/// so both agree on exactly which events are stable.
async fn current_xmin(pool: &PgPool) -> Result<i64, Error> {
    let row = sqlx::query("SELECT pg_snapshot_xmin(pg_current_snapshot())::text::bigint AS xmin")
        .fetch_one(pool)
        .await?;
    Ok(row.get("xmin"))
}

/// Load the next stable batch after `cursor`, ordered by `(xid, position)`.
///
/// Only events from settled transactions (`xid < xmin`) are returned, using the
/// caller-supplied `xmin` so the batch and the cycle's frontier share one
/// boundary.
async fn load_stable_batch<Id, M>(
    pool: &PgPool,
    filters: &[event::Filter<Id, i64>],
    cursor: Watermark,
    xmin: i64,
) -> Result<Vec<EventRow<Id, M>>, Error>
where
    Id: Display + FromStr + Sync,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: serde::de::DeserializeOwned,
{
    let mut qb = select_after(Some(&cursor), filters);
    qb.push(" AND xid < ").push_bind(xmin);
    qb.push(" ORDER BY xid, position LIMIT ")
        .push_bind(i64::try_from(BATCH_LIMIT).expect("BATCH_LIMIT fits in i64"));

    let rows = qb.build().fetch_all(pool).await?;
    rows.iter().map(row_to_event::<Id, M>).collect()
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
        let pool = self.pool.clone();
        let wakeups = Arc::clone(&self.wakeups);
        let filters = filters.to_vec();
        let mut cursor = from.unwrap_or(Watermark::START);

        async_stream::stream! {
            let mut wakeups = wakeups.subscribe();
            let mut ticker = tokio::time::interval(POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                // Capture the stability boundary once, then drain and derive the
                // frontier against the *same* `xmin`. This is the correctness
                // crux: if the frontier used a fresher `xmin` than the drain, a
                // matching event could have become stable in `(cursor, frontier]`
                // without being delivered, and advancing a waiter past it would
                // break read-your-writes. Tying both to one `xmin` makes the
                // frontier provably cover only delivered matching events.
                let xmin = match retry(|| current_xmin(&pool)).await {
                    Ok(xmin) => xmin,
                    Err(error) => {
                        yield Err(error);
                        return;
                    }
                };

                // Drain every stable event (`xid < xmin`) past the cursor.
                loop {
                    let batch = match retry(|| load_stable_batch::<Id, M>(&pool, &filters, cursor, xmin)).await {
                        Ok(batch) => batch,
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    };

                    let drained = batch.len();
                    for (xid, event) in batch {
                        cursor = Watermark { xid, position: event.position };
                        yield Ok(Delivery::Event(Checkpointed { checkpoint: cursor, event }));
                    }

                    if drained < BATCH_LIMIT {
                        break;
                    }
                }

                // Every matching event with `xid < xmin` is now delivered, so the
                // highest checkpoint guaranteed delivered is everything strictly
                // below the boundary: `(xmin - 1, i64::MAX)`. This synthetic
                // watermark only advances waiters' global progress; it is never a
                // resume or dedup cursor (those use real event watermarks), and a
                // later real event has `xid >= xmin`, so it sorts strictly above
                // the frontier and is never skipped.
                if let Some(frontier) = Watermark::last_before(xmin) {
                    yield Ok(Delivery::Frontier(frontier));
                }

                // Wait for a commit notification or the poll tick.
                tokio::select! {
                    Ok(()) = wakeups.changed() => {}
                    _ = ticker.tick() => {}
                }
            }
        }
    }

    async fn frontier(&self) -> Result<Option<Self::Checkpoint>, Self::Error> {
        Ok(Watermark::last_before(current_xmin(&self.pool).await?))
    }

    fn load_range(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
        after: Option<&Self::Checkpoint>,
        up_to: Option<&Self::Checkpoint>,
    ) -> impl Stream<Item = Result<event::Envelope<Id, i64, serde_json::Value, M>, Self::Error>> + Send
    {
        let mut query = select_after(after, filters);
        if let Some(up_to) = up_to {
            query
                .push(" AND (xid, position) <= (")
                .push_bind(up_to.xid)
                .push(", ")
                .push_bind(up_to.position)
                .push(")");
        }
        query.push(" ORDER BY xid, position");

        // Planned each time, as in `load_events`.
        async_stream::try_stream! {
            for await row in query.build().persistent(false).fetch(&self.pool) {
                let (_, event) = row_to_event::<Id, M>(&row?)?;
                yield event;
            }
        }
    }

    async fn latest_matching_checkpoint(
        &self,
        filters: &[event::Filter<Self::Id, Self::Position>],
    ) -> Result<Option<Self::Checkpoint>, Self::Error> {
        let mut qb = QueryBuilder::<Postgres>::new("SELECT xid, position FROM es_events WHERE ");
        push_filter_predicate(&mut qb, filters);
        qb.push(" ORDER BY xid DESC, position DESC LIMIT 1");

        let row = qb.build().fetch_optional(&self.pool).await?;
        Ok(row.map(|row| Watermark {
            xid: row.get("xid"),
            position: row.get("position"),
        }))
    }

    async fn latest_checkpoint(&self) -> Result<Option<Self::Checkpoint>, Self::Error> {
        // Unfiltered, plain visibility: the caller's just-committed write is
        // included. Not `xmin`-gated — the token need only *become* stable,
        // which it does once the writing transaction finishes and `xmin` passes
        // it.
        let row = sqlx::query(
            "SELECT xid, position FROM es_events ORDER BY xid DESC, position DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| Watermark {
            xid: row.get("xid"),
            position: row.get("position"),
        }))
    }
}
