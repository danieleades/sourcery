//! Postgres-backed event sourcing implementations.
//!
//! This crate provides `PostgreSQL` implementations of the core Sourcery
//! traits:
//!
//! - [`Store`] - An implementation of [`sourcery_core::store::EventStore`]
//! - [`snapshot::Store`] - An implementation of
//!   [`sourcery_core::snapshot::SnapshotStore`]
//!
//! Both use the same database and can share a connection pool.

pub mod snapshot;
pub mod subscription;

use std::{fmt::Display, marker::PhantomData, str::FromStr};

use nonempty::NonEmpty;
use serde::{Serialize, de::DeserializeOwned};
use sourcery_core::{
    concurrency::ConcurrencyConflict,
    event::DomainEvent,
    store::{
        CommitError, Committed, EventFilter, EventStore, GloballyOrderedStore, LoadEventsResult,
        OptimisticCommitError, StoredEvent,
    },
};
use sqlx::{PgPool, Postgres, QueryBuilder, Row};

/// Error type for `PostgreSQL` event store operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Query execution or transaction failure.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// Invalid position value supplied by a caller.
    #[error("invalid position value from database: {0}")]
    InvalidPosition(i64),
    /// Insert operation returned no positions for written events.
    #[error("database did not return an inserted position")]
    MissingReturnedPosition,
    /// Event serialisation failed before writing.
    #[error("serialization error: {0}")]
    Serialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
    /// Event deserialisation failed while loading/replaying.
    #[error("deserialization error: {0}")]
    Deserialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
    /// A stored `aggregate_id` could not be parsed back into the store's `Id`
    /// type. The key column is `TEXT`, so this only triggers on a value outside
    /// the range of `Id`'s string encoding (e.g. corruption or a manual edit).
    #[error("invalid aggregate id {raw:?}: {source}")]
    KeyDecode {
        /// The raw `TEXT` value read from the column.
        raw: String,
        /// The `FromStr` error returned by the `Id` type.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
}

/// A PostgreSQL-backed [`EventStore`].
///
/// Generic over the aggregate identifier `Id` and the metadata type `M`,
/// mirroring the in-memory [`Store`](sourcery_core::store::inmemory::Store).
/// The `Id` is stored in a `TEXT` column via its [`Display`]/[`FromStr`]
/// encoding, so any string-convertible id type works (`uuid::Uuid`, `String`,
/// or a domain newtype).
///
/// Other defaults are intentionally conservative:
/// - Positions are global and monotonic (`i64`, backed by `BIGSERIAL`).
/// - Metadata is stored as `jsonb` (`M: Serialize + DeserializeOwned`).
/// - Event data is stored as `jsonb`.
#[derive(Clone)]
pub struct Store<Id, M> {
    pool: PgPool,
    _phantom: PhantomData<(Id, M)>,
}

impl<Id, M> Store<Id, M> {
    /// Construct a `PostgreSQL` event store from a connection pool.
    #[must_use]
    pub const fn new(pool: PgPool) -> Self {
        Self {
            pool,
            _phantom: PhantomData,
        }
    }
}

impl<Id, M> Store<Id, M>
where
    Id: Sync,
    M: Sync,
{
    /// Apply the initial schema (idempotent).
    ///
    /// This uses `CREATE TABLE IF NOT EXISTS` style DDL so it can be run on
    /// startup. The `aggregate_id` columns are `TEXT` so the store is generic
    /// over `Id`.
    ///
    /// # Migrating an existing UUID deployment
    ///
    /// Stores created before `Id` became generic used a native `UUID` column.
    /// To adopt this schema, run once per table:
    ///
    /// ```sql
    /// ALTER TABLE es_streams   ALTER COLUMN aggregate_id TYPE TEXT USING aggregate_id::text;
    /// ALTER TABLE es_events    ALTER COLUMN aggregate_id TYPE TEXT USING aggregate_id::text;
    /// ALTER TABLE es_snapshots ALTER COLUMN aggregate_id TYPE TEXT USING aggregate_id::text;
    /// ```
    ///
    /// # Repairing streams written by earlier versions
    ///
    /// Before 0.3, concurrent unchecked commits to one stream could leave its
    /// recorded version behind its newest event, after which every optimistic
    /// commit to that stream failed. To repair affected streams, run once while
    /// no writers are active:
    ///
    /// ```sql
    /// UPDATE es_streams s SET last_position = e.head
    /// FROM (SELECT aggregate_kind, aggregate_id, max(position) AS head
    ///       FROM es_events GROUP BY aggregate_kind, aggregate_id) e
    /// WHERE (s.aggregate_kind, s.aggregate_id) = (e.aggregate_kind, e.aggregate_id)
    ///   AND s.last_position IS DISTINCT FROM e.head;
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a `sqlx::Error` if any of the schema creation queries fail.
    #[tracing::instrument(skip(self))]
    pub async fn migrate(&self) -> Result<(), sqlx::Error> {
        // Streams track per-aggregate last position for optimistic concurrency.
        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS es_streams (
                aggregate_kind TEXT NOT NULL,
                aggregate_id   TEXT NOT NULL,
                last_position  BIGINT NULL,
                PRIMARY KEY (aggregate_kind, aggregate_id)
            )
            ",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r"
            CREATE TABLE IF NOT EXISTS es_events (
                position       BIGSERIAL PRIMARY KEY,
                aggregate_kind TEXT NOT NULL,
                aggregate_id   TEXT NOT NULL,
                event_kind     TEXT NOT NULL,
                data           JSONB NOT NULL,
                metadata       JSONB NOT NULL,
                xid            BIGINT NOT NULL DEFAULT pg_current_xact_id()::text::bigint,
                created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
            )
            ",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r"CREATE INDEX IF NOT EXISTS es_events_by_kind_and_position ON es_events(event_kind, position)",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            r"CREATE INDEX IF NOT EXISTS es_events_by_stream_and_position ON es_events(aggregate_kind, aggregate_id, position)",
        )
        .execute(&self.pool)
        .await?;

        // Drives the subscription cursor: events are delivered in (xid,
        // position) order, gated by the transaction-id high-water-mark.
        sqlx::query(
            r"CREATE INDEX IF NOT EXISTS es_events_by_xid_and_position ON es_events(xid, position)",
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

/// Map a result row into a [`StoredEvent`]. The query must select the standard
/// event columns: `aggregate_kind, aggregate_id, event_kind, position, data,
/// metadata`.
pub(crate) fn row_to_stored_event<Id, M>(
    row: &sqlx::postgres::PgRow,
) -> Result<StoredEvent<Id, i64, serde_json::Value, M>, Error>
where
    Id: FromStr,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: DeserializeOwned,
{
    let aggregate_kind: String = row.try_get("aggregate_kind")?;
    let raw_id: String = row.try_get("aggregate_id")?;
    let aggregate_id: Id =
        raw_id
            .parse()
            .map_err(|source: <Id as FromStr>::Err| Error::KeyDecode {
                raw: raw_id,
                source: Box::new(source),
            })?;
    let event_kind: String = row.try_get("event_kind")?;
    let position: i64 = row.try_get("position")?;
    let data: sqlx::types::Json<serde_json::Value> = row.try_get("data")?;
    let metadata: sqlx::types::Json<M> = row.try_get("metadata")?;

    Ok(StoredEvent {
        aggregate_kind,
        aggregate_id,
        kind: event_kind,
        position,
        data: data.0,
        metadata: metadata.0,
    })
}

/// Serialise events to `(kind, json)` pairs, reporting the offending index on
/// failure so callers can build their commit-specific `Serialization` variant.
fn serialize_events<E>(
    events: &NonEmpty<E>,
) -> Result<Vec<(String, serde_json::Value)>, (usize, Error)>
where
    E: sourcery_core::event::EventKind + serde::Serialize,
{
    let mut prepared = Vec::with_capacity(events.len());
    for (index, event) in events.iter().enumerate() {
        let data =
            serde_json::to_value(event).map_err(|e| (index, Error::Serialization(Box::new(e))))?;
        prepared.push((event.kind().to_string(), data));
    }
    Ok(prepared)
}

/// Lock the stream's row, creating it if absent, and return its current
/// version.
///
/// Every commit takes this lock *before* its events draw positions, so
/// positions within a stream follow commit order and `last_position` only ever
/// moves forward.
async fn lock_stream(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    aggregate_kind: &str,
    aggregate_id: &str,
) -> Result<Option<i64>, Error> {
    // `DO UPDATE` (a no-op here) rather than `DO NOTHING`: only the former
    // locks and returns a row that already exists.
    Ok(sqlx::query_scalar(
        r"
        INSERT INTO es_streams (aggregate_kind, aggregate_id, last_position)
        VALUES ($1, $2, NULL)
        ON CONFLICT (aggregate_kind, aggregate_id)
        DO UPDATE SET last_position = es_streams.last_position
        RETURNING last_position
        ",
    )
    .bind(aggregate_kind)
    .bind(aggregate_id)
    .fetch_one(&mut **tx)
    .await?)
}

/// Shared tail of both commit paths: insert the prepared events, advance the
/// stream's `last_position`, notify subscribers, and commit the transaction.
///
/// Takes ownership of `tx` and commits it. Returns the position of the last
/// event written.
async fn append_events_and_commit<Id, M>(
    mut tx: sqlx::Transaction<'_, Postgres>,
    aggregate_kind: &str,
    aggregate_id: &Id,
    prepared: Vec<(String, serde_json::Value)>,
    metadata: &M,
) -> Result<i64, Error>
where
    Id: Display + Sync,
    M: Serialize + Sync,
{
    let aggregate_id = aggregate_id.to_string();
    let mut qb = QueryBuilder::<Postgres>::new(
        "INSERT INTO es_events (aggregate_kind, aggregate_id, event_kind, data, metadata) ",
    );
    qb.push_values(prepared, |mut b, (kind, data)| {
        b.push_bind(aggregate_kind);
        b.push_bind(&aggregate_id);
        b.push_bind(kind);
        b.push_bind(sqlx::types::Json(data));
        b.push_bind(sqlx::types::Json(metadata));
    });
    qb.push(" RETURNING position");

    let rows: Vec<i64> = qb.build_query_scalar().fetch_all(&mut *tx).await?;
    let last_position = *rows.last().ok_or(Error::MissingReturnedPosition)?;

    sqlx::query(
        r"
            UPDATE es_streams
            SET last_position = $1
            WHERE aggregate_kind = $2 AND aggregate_id = $3
            ",
    )
    .bind(last_position)
    .bind(aggregate_kind)
    .bind(&aggregate_id)
    .execute(&mut *tx)
    .await?;

    // Wake live subscribers on commit (best-effort low-latency signal; the
    // subscriber's poll fallback covers any missed notification).
    sqlx::query("SELECT pg_notify($1, '')")
        .bind(subscription::NOTIFY_CHANNEL)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(last_position)
}

impl<Id, M> EventStore for Store<Id, M>
where
    Id: Clone + Send + Sync + 'static + Display + FromStr,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    type Data = serde_json::Value;
    type Error = Error;
    type Id = Id;
    type Metadata = M;
    type Position = i64;

    fn decode_event<E>(
        &self,
        stored: &StoredEvent<Self::Id, Self::Position, Self::Data, Self::Metadata>,
    ) -> Result<E, Self::Error>
    where
        E: DomainEvent + serde::de::DeserializeOwned,
    {
        E::deserialize(&stored.data).map_err(|e| Error::Deserialization(Box::new(e)))
    }

    async fn stream_version<'a>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
    ) -> Result<Option<Self::Position>, Self::Error> {
        let result: Option<i64> = sqlx::query_scalar(
            r"SELECT last_position FROM es_streams WHERE aggregate_kind = $1 AND aggregate_id = $2",
        )
        .bind(aggregate_kind)
        .bind(aggregate_id.to_string())
        .fetch_optional(&self.pool)
        .await?
        .flatten();

        Ok(result)
    }

    #[tracing::instrument(
        skip(self, events, metadata),
        fields(
            aggregate_kind,
            aggregate_id = %aggregate_id,
            events_len = events.len()
        )
    )]
    async fn commit_events<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> Result<Committed<i64>, CommitError<Self::Error>>
    where
        E: sourcery_core::event::EventKind + serde::Serialize + Send + Sync + 'a,
        Self::Metadata: Clone,
    {
        let prepared = serialize_events(&events)
            .map_err(|(index, source)| CommitError::Serialization { index, source })?;

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CommitError::Store(Error::Database(e)))?;

        lock_stream(&mut tx, aggregate_kind, &aggregate_id.to_string())
            .await
            .map_err(CommitError::Store)?;

        let last_position =
            append_events_and_commit(tx, aggregate_kind, aggregate_id, prepared, metadata)
                .await
                .map_err(CommitError::Store)?;

        Ok(Committed { last_position })
    }

    #[tracing::instrument(
        skip(self, events, metadata),
        fields(
            aggregate_kind,
            aggregate_id = %aggregate_id,
            expected_version,
            events_len = events.len()
        )
    )]
    async fn commit_events_optimistic<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a Self::Id,
        expected_version: Option<Self::Position>,
        events: NonEmpty<E>,
        metadata: &'a Self::Metadata,
    ) -> Result<Committed<i64>, OptimisticCommitError<i64, Self::Error>>
    where
        E: sourcery_core::event::EventKind + serde::Serialize + Send + Sync + 'a,
        Self::Metadata: Clone,
    {
        let prepared = serialize_events(&events)
            .map_err(|(index, source)| OptimisticCommitError::Serialization { index, source })?;

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| OptimisticCommitError::Store(Error::Database(e)))?;

        let current = lock_stream(&mut tx, aggregate_kind, &aggregate_id.to_string())
            .await
            .map_err(OptimisticCommitError::Store)?;

        if current != expected_version {
            return Err(OptimisticCommitError::Conflict(ConcurrencyConflict {
                expected: expected_version,
                actual: current,
            }));
        }

        let last_position =
            append_events_and_commit(tx, aggregate_kind, aggregate_id, prepared, metadata)
                .await
                .map_err(OptimisticCommitError::Store)?;

        Ok(Committed { last_position })
    }

    #[allow(clippy::type_complexity)]
    #[tracing::instrument(skip(self, filters), fields(filters_len = filters.len()))]
    async fn load_events<'a>(
        &'a self,
        filters: &'a [EventFilter<Self::Id, Self::Position>],
    ) -> LoadEventsResult<Self::Id, Self::Position, Self::Data, Self::Metadata, Self::Error> {
        if filters.is_empty() {
            return Ok(Vec::new());
        }

        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT aggregate_kind, aggregate_id, event_kind, position, data, metadata FROM (",
        );

        for (i, filter) in filters.iter().enumerate() {
            if i > 0 {
                // `UNION` (not `UNION ALL`) dedups events matched by more than
                // one filter — e.g. a global `events()` filter overlapping an
                // `events_for()` filter on the same kind — so an event is
                // applied to a projection exactly once. Rows are unique per
                // event (`position` is the primary key and is selected), so the
                // only rows `UNION` collapses are genuine duplicates. This
                // keeps the result consistent with the in-memory store.
                qb.push(" UNION ");
            }

            qb.push(
                "SELECT aggregate_kind, aggregate_id, event_kind, position, data, metadata FROM \
                 es_events WHERE event_kind = ",
            )
            .push_bind(&filter.event_kind);

            if let Some(kind) = &filter.aggregate_kind {
                qb.push(" AND aggregate_kind = ").push_bind(kind);
            }

            if let Some(id) = &filter.aggregate_id {
                qb.push(" AND aggregate_id = ").push_bind(id.to_string());
            }

            if let Some(after) = filter.after_position {
                if after < 0 {
                    return Err(Error::InvalidPosition(after));
                }
                qb.push(" AND position > ").push_bind(after);
            }
        }

        qb.push(") t ORDER BY position ASC");

        let rows = qb.build().fetch_all(&self.pool).await?;
        rows.iter().map(row_to_stored_event::<Id, M>).collect()
    }
}

impl<Id, M> GloballyOrderedStore for Store<Id, M>
where
    Id: Clone + Send + Sync + 'static + Display + FromStr,
    <Id as FromStr>::Err: std::error::Error + Send + Sync + 'static,
    M: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
}

#[cfg(test)]
mod tests {
    use std::error::Error as StdError;

    use super::Error;

    #[test]
    fn key_decode_error_includes_raw_value_in_display() {
        let err = Error::KeyDecode {
            raw: "not-a-valid-id".to_string(),
            source: "bad format".into(),
        };
        let msg = err.to_string();
        assert!(msg.contains("not-a-valid-id"));
        assert!(err.source().is_some());
    }
}
