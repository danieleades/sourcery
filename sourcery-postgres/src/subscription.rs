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
//! `(xid, position)`, exactly what [`SubscribableStore`] requires.
//!
//! `LISTEN/NOTIFY` provides low-latency wake-ups; a periodic poll is the
//! correctness safety-net, because a rolled-back oldest transaction advances
//! `xmin` without emitting a notification, and notifications are best-effort.

use std::{fmt::Display, pin::Pin, str::FromStr, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sourcery_core::{
    snapshot::{
        OfferSnapshotError, Snapshot, SnapshotOffer, SnapshotStore, inmemory::SnapshotPolicy,
    },
    store::{EventFilter, StoredEvent},
    subscription::{Checkpointed, CheckpointedEvents, Delivery, SubscribableStore},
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
type EventRow<Id, M> = (i64, StoredEvent<Id, i64, serde_json::Value, M>);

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

impl Watermark {
    /// Sorts before every event.
    const START: Self = Self {
        xid: 0,
        position: 0,
    };
}

/// Append the filter match clause: an `OR` of per-filter predicates, wrapped in
/// parentheses. An empty filter set matches nothing (`false`).
fn push_filter_predicate<'a, Id: Display>(
    qb: &mut QueryBuilder<'a, Postgres>,
    filters: &'a [EventFilter<Id, i64>],
) {
    qb.push("(");
    if filters.is_empty() {
        qb.push("false");
    }
    for (i, filter) in filters.iter().enumerate() {
        if i > 0 {
            qb.push(" OR ");
        }
        qb.push("(event_kind = ")
            .push_bind(filter.event_kind.as_str());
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

/// Build a [`StoredEvent`] and its `xid` from a result row.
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
    filters: &[EventFilter<Id, i64>],
    cursor: Watermark,
    xmin: i64,
) -> Result<Vec<EventRow<Id, M>>, Error>
where
    Id: Display + FromStr + Sync,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: serde::de::DeserializeOwned,
{
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT aggregate_kind, aggregate_id, event_kind, position, xid, data, metadata FROM \
         es_events WHERE xid < ",
    );
    qb.push_bind(xmin).push(" AND (xid, position) > (");
    qb.push_bind(cursor.xid)
        .push(", ")
        .push_bind(cursor.position)
        .push(") AND ");
    push_filter_predicate(&mut qb, filters);
    qb.push(" ORDER BY xid, position LIMIT ")
        .push_bind(i64::try_from(BATCH_LIMIT).expect("BATCH_LIMIT fits in i64"));

    let rows = qb.build().fetch_all(pool).await?;
    rows.iter().map(row_to_event::<Id, M>).collect()
}

impl<Id, M> SubscribableStore for Store<Id, M>
where
    Id: Clone + PartialEq + Send + Sync + 'static + Display + FromStr,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + 'static,
{
    type Checkpoint = Watermark;

    fn subscribe(
        &self,
        filters: &[EventFilter<Self::Id, Self::Position>],
        from: Option<Self::Checkpoint>,
    ) -> Pin<Box<impl futures_core::Stream<Item = Result<Delivery<Self>, Self::Error>> + Send + '_>>
    {
        let pool = self.pool.clone();
        let wakeups = Arc::clone(&self.wakeups);
        let filters = filters.to_vec();
        let mut cursor = from.unwrap_or(Watermark::START);

        Box::pin(async_stream::stream! {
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
                if let Some(frontier_xid) = xmin.checked_sub(1) {
                    let frontier = Watermark {
                        xid: frontier_xid,
                        position: i64::MAX,
                    };
                    yield Ok(Delivery::Frontier(frontier));
                }

                // Wait for a commit notification or the poll tick.
                tokio::select! {
                    Ok(()) = wakeups.changed() => {}
                    _ = ticker.tick() => {}
                }
            }
        })
    }

    async fn load_checkpointed(
        &self,
        filters: &[EventFilter<Self::Id, Self::Position>],
        from: Option<&Self::Checkpoint>,
    ) -> Result<CheckpointedEvents<Self>, Self::Error> {
        let from = from.copied().unwrap_or(Watermark::START);
        // `settled` is evaluated against the same snapshot that decides which
        // rows are visible, so the boundary and the rows cannot disagree.
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT aggregate_kind, aggregate_id, event_kind, position, xid, data, metadata, xid \
             < pg_snapshot_xmin(pg_current_snapshot())::text::bigint AS settled FROM es_events \
             WHERE (xid, position) > (",
        );
        qb.push_bind(from.xid)
            .push(", ")
            .push_bind(from.position)
            .push(") AND ");
        push_filter_predicate(&mut qb, filters);
        qb.push(" ORDER BY xid, position");

        let rows = qb.build().fetch_all(&self.pool).await?;
        // Rows are ordered by `xid`, so the settled ones form a prefix.
        let settled = rows.partition_point(|row| row.get("settled"));
        let events = rows
            .iter()
            .map(|row| {
                let (xid, event) = row_to_event::<Id, M>(row)?;
                let checkpoint = Watermark {
                    xid,
                    position: event.position,
                };
                Ok(Checkpointed { checkpoint, event })
            })
            .collect::<Result<_, Error>>()?;
        Ok(CheckpointedEvents { events, settled })
    }

    async fn current_checkpoint(
        &self,
        filters: &[EventFilter<Self::Id, Self::Position>],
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

    async fn checkpoint_for_position(
        &self,
        position: &Self::Position,
    ) -> Result<Option<Self::Checkpoint>, Self::Error> {
        // `position` is the global `BIGSERIAL PRIMARY KEY`, so this is a single
        // point lookup of the writing transaction's id.
        let row = sqlx::query("SELECT xid FROM es_events WHERE position = $1")
            .bind(position)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|row| Watermark {
            xid: row.get("xid"),
            position: *position,
        }))
    }
}

/// Durable storage for subscription checkpoints (and the projection state they
/// resume).
///
/// This is a [`SnapshotStore`] whose position is a [`Watermark`], backed by a
/// dedicated `es_subscriptions` table. It is keyed by `(projection_kind,
/// instance_id)`, where `instance_id` is the JSON serialisation of the
/// projection's `InstanceId` — so any `Serialize` instance type works,
/// including `()` for singletons.
///
/// Pass it to
/// [`Repository::subscribe_with_snapshots`](sourcery_core::repository::Repository::subscribe_with_snapshots)
/// to make a subscription resumable across restarts.
#[derive(Clone)]
pub struct CheckpointStore {
    pool: PgPool,
    policy: SnapshotPolicy,
}

impl std::fmt::Debug for CheckpointStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckpointStore")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

impl CheckpointStore {
    /// Persist the checkpoint after every processed event.
    #[must_use]
    pub const fn always(pool: PgPool) -> Self {
        Self {
            pool,
            policy: SnapshotPolicy::Always,
        }
    }

    /// Persist the checkpoint every `n` events.
    #[must_use]
    pub const fn every(pool: PgPool, n: u64) -> Self {
        Self {
            pool,
            policy: SnapshotPolicy::EveryNEvents(n),
        }
    }

    /// Never persist (load-only); the subscription replays from scratch on
    /// restart.
    #[must_use]
    pub const fn never(pool: PgPool) -> Self {
        Self {
            pool,
            policy: SnapshotPolicy::Never,
        }
    }

    /// Apply the subscription-checkpoint schema (idempotent).
    ///
    /// # Errors
    ///
    /// Returns a `sqlx::Error` if the schema creation query fails.
    #[tracing::instrument(skip(self))]
    pub async fn migrate(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS es_subscriptions (
                projection_kind TEXT NOT NULL,
                instance_id     TEXT NOT NULL,
                xid             BIGINT NOT NULL,
                position        BIGINT NOT NULL,
                data            JSONB NOT NULL,
                created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
                PRIMARY KEY (projection_kind, instance_id)
            )
            ",
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

/// Serialise an instance identifier into the `TEXT` storage key.
fn instance_key<K: Serialize>(id: &K) -> Result<String, Error> {
    serde_json::to_string(id).map_err(|e| Error::Serialization(Box::new(e)))
}

impl<K> SnapshotStore<K> for CheckpointStore
where
    K: Serialize + Send + Sync,
{
    type Error = Error;
    type Position = Watermark;

    #[tracing::instrument(skip(self, id))]
    async fn load<T>(&self, kind: &str, id: &K) -> Result<Option<Snapshot<Watermark, T>>, Error>
    where
        T: DeserializeOwned,
    {
        let instance = instance_key(id)?;
        let row = sqlx::query(
            r"
            SELECT xid, position, data
            FROM es_subscriptions
            WHERE projection_kind = $1 AND instance_id = $2
            ",
        )
        .bind(kind)
        .bind(&instance)
        .fetch_optional(&self.pool)
        .await?;

        row.map(|row| {
            let xid: i64 = row.get("xid");
            let position: i64 = row.get("position");
            let data: sqlx::types::Json<serde_json::Value> = row.get("data");
            serde_json::from_value::<T>(data.0)
                .map(|data| Snapshot {
                    position: Watermark { xid, position },
                    data,
                })
                .map_err(|e| Error::Deserialization(Box::new(e)))
        })
        .transpose()
    }

    #[tracing::instrument(skip(self, id, create_snapshot))]
    async fn offer_snapshot<CE, T, Create>(
        &self,
        kind: &str,
        id: &K,
        events_since_last_snapshot: u64,
        create_snapshot: Create,
    ) -> Result<SnapshotOffer, OfferSnapshotError<Self::Error, CE>>
    where
        CE: std::error::Error + Send + Sync + 'static,
        T: Serialize,
        Create: FnOnce() -> Result<Snapshot<Self::Position, T>, CE> + Send,
    {
        let instance = instance_key(id).map_err(OfferSnapshotError::Snapshot)?;

        let prepared = if self.policy.should_snapshot(events_since_last_snapshot) {
            match create_snapshot() {
                Ok(snapshot) => serde_json::to_value(&snapshot.data)
                    .map(|data| Some((snapshot.position, data)))
                    .map_err(|e| OfferSnapshotError::Snapshot(Error::Serialization(Box::new(e)))),
                Err(e) => Err(OfferSnapshotError::Create(e)),
            }
        } else {
            Ok(None)
        }?;

        let Some((watermark, data)) = prepared else {
            return Ok(SnapshotOffer::Declined);
        };

        // Upsert, but only advance when the new checkpoint is strictly ahead,
        // so a slower concurrent writer can never roll the cursor backwards.
        let result = sqlx::query(
            r"
            INSERT INTO es_subscriptions (projection_kind, instance_id, xid, position, data)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (projection_kind, instance_id)
            DO UPDATE SET xid = EXCLUDED.xid, position = EXCLUDED.position, data = EXCLUDED.data
            WHERE (es_subscriptions.xid, es_subscriptions.position)
                < (EXCLUDED.xid, EXCLUDED.position)
            ",
        )
        .bind(kind)
        .bind(&instance)
        .bind(watermark.xid)
        .bind(watermark.position)
        .bind(sqlx::types::Json(data))
        .execute(&self.pool)
        .await
        .map_err(|e| OfferSnapshotError::Snapshot(Error::Database(e)))?;

        Ok(if result.rows_affected() > 0 {
            SnapshotOffer::Stored
        } else {
            SnapshotOffer::Declined
        })
    }
}
