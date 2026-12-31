//! PostgreSQL-backed snapshot store implementation.
//!
//! This module provides [`Store`], an implementation of
//! [`sourcery_core::snapshot::Store`] for `PostgreSQL`.

use std::marker::PhantomData;

use serde::{Serialize, de::DeserializeOwned};
use sourcery_core::snapshot::{self, Snapshot};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, types::Json};

use crate::{begin_migration, subscription::Checkpoint};

/// Error type for `PostgreSQL` snapshot operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Database error during snapshot operations.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// Serialisation error.
    #[error("serialization error: {0}")]
    Serialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
    /// Deserialisation error.
    #[error("deserialization error: {0}")]
    Deserialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

/// A PostgreSQL-backed snapshot store.
///
/// It works for aggregates, projections, subscriptions and reactors. `Pos` is
/// what a snapshot records about how far it got, and is inferred from where the
/// store is used:
///
/// | Used for | `Pos` | Table |
/// |---|---|---|
/// | Aggregates | `i64`, the position in the stream | `es_snapshots` |
/// | Projections, subscriptions and reactors | [`Checkpoint`] | `es_checkpoints` |
///
/// The tables are separate so that an aggregate and a projection can share a
/// kind and an id.
///
/// The `id` column holds the id serialised as JSON, so any `Id: Serialize`
/// works, including `()`. Ids must serialise **deterministically and
/// injectively**, as all ordinary id types do; avoid `HashMap`/`HashSet` fields
/// and lossy `#[serde(skip)]`.
///
/// # Example
///
/// ```ignore
/// snapshot::postgres::migrate(&pool).await?;
///
/// let repo = Repository::new(event_store)
///     .with_snapshots(snapshot::postgres::Store::new(pool.clone()), snapshot::Policy::Every(100));
/// let subscription = repo
///     .subscribe::<Dashboard>(())
///     .with_snapshots(snapshot::postgres::Store::new(pool), snapshot::Policy::Every(100))
///     .start()
///     .await?;
/// ```
pub struct Store<Pos> {
    pool: PgPool,
    position: PhantomData<fn() -> Pos>,
}

mod private {
    use crate::subscription::Checkpoint;

    /// A position that a snapshot can record.
    pub trait Position: Send + Sync {
        /// Goes into SQL unescaped, so it must be a plain name.
        const TABLE: &'static str;

        fn from_column(position: i64) -> Self;
        fn into_column(self) -> i64;
    }

    impl Position for i64 {
        const TABLE: &'static str = "es_snapshots";

        fn from_column(position: i64) -> Self {
            position
        }

        fn into_column(self) -> i64 {
            self
        }
    }

    impl Position for Checkpoint {
        const TABLE: &'static str = "es_checkpoints";

        fn from_column(position: i64) -> Self {
            Self(position)
        }

        fn into_column(self) -> i64 {
            self.0
        }
    }
}

impl<Pos> Clone for Store<Pos> {
    fn clone(&self) -> Self {
        Self::new(self.pool.clone())
    }
}

impl<Pos> std::fmt::Debug for Store<Pos> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl<Pos> Store<Pos> {
    /// Create a store using this connection pool.
    #[must_use]
    pub const fn new(pool: PgPool) -> Self {
        Self {
            pool,
            position: PhantomData,
        }
    }
}

/// Create the tables for every kind of [`Store`], if they don't exist.
///
/// Several instances of an application can call this at once.
///
/// # Errors
///
/// Returns a `sqlx::Error` if a schema creation query fails.
#[tracing::instrument(skip(pool))]
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = begin_migration(pool).await?;
    create_table::<i64>(&mut tx).await?;
    create_table::<Checkpoint>(&mut tx).await?;
    tx.commit().await
}

async fn create_table<Pos: private::Position>(
    connection: &mut PgConnection,
) -> Result<(), sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!(
        r"
        CREATE TABLE IF NOT EXISTS {table} (
            kind       TEXT NOT NULL,
            id         TEXT NOT NULL,
            position   BIGINT NOT NULL,
            data       JSONB NOT NULL,
            created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
            PRIMARY KEY (kind, id)
        )
        ",
        table = Pos::TABLE,
    )))
    .execute(connection)
    .await?;
    Ok(())
}

/// Serialise an id into the `id` column. Ids are never read back.
fn id_key<Id: Serialize>(id: &Id) -> Result<String, Error> {
    serde_json::to_string(id).map_err(|e| Error::Serialization(Box::new(e)))
}

impl<Id, Pos> snapshot::Store<Id> for Store<Pos>
where
    Id: Serialize + Send + Sync,
    Pos: private::Position,
{
    type Error = Error;
    type Position = Pos;

    #[tracing::instrument(skip(self, id))]
    async fn load<T>(&self, kind: &str, id: &Id) -> Result<Option<Snapshot<Pos, T>>, Error>
    where
        T: DeserializeOwned,
    {
        let query = format!(
            "SELECT position, data FROM {} WHERE kind = $1 AND id = $2",
            Pos::TABLE
        );
        let row: Option<(i64, Json<serde_json::Value>)> = sqlx::query_as(AssertSqlSafe(query))
            .bind(kind)
            .bind(id_key(id)?)
            .fetch_optional(&self.pool)
            .await?;

        tracing::trace!(found = row.is_some(), "snapshot lookup");
        row.map(|(position, Json(data))| {
            let data =
                serde_json::from_value(data).map_err(|e| Error::Deserialization(Box::new(e)))?;
            Ok(Snapshot {
                position: Pos::from_column(position),
                data,
            })
        })
        .transpose()
    }

    #[tracing::instrument(skip(self, id, snapshot))]
    async fn save<T>(&self, kind: &str, id: &Id, snapshot: Snapshot<Pos, T>) -> Result<(), Error>
    where
        T: Serialize + Send,
    {
        let data =
            serde_json::to_value(&snapshot.data).map_err(|e| Error::Serialization(Box::new(e)))?;

        // The `WHERE` clause keeps a slower concurrent writer from replacing a
        // later snapshot with an earlier one.
        sqlx::query(AssertSqlSafe(format!(
            r"
            INSERT INTO {0} (kind, id, position, data)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (kind, id)
            DO UPDATE SET position = EXCLUDED.position, data = EXCLUDED.data, created_at = now()
            WHERE {0}.position < EXCLUDED.position
            ",
            Pos::TABLE
        )))
        .bind(kind)
        .bind(id_key(id)?)
        .bind(snapshot.position.into_column())
        .bind(Json(data))
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
