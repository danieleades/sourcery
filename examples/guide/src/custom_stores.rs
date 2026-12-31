//! Code for `reference/custom-stores.md`.

// The bodies are left to the reader.
#![allow(clippy::todo, unused_variables)]

// ANCHOR: store
use futures_core::Stream;
use serde::{Serialize, de::DeserializeOwned};
use sourcery::{
    DomainEvent,
    event::{self, NonEmpty},
};

pub struct Store {
    pool: sqlx::PgPool,
}

impl event::Store for Store {
    // `()` until the store supports subscriptions
    type Checkpoint = ();
    type Data = serde_json::Value;
    type Error = sqlx::Error;
    type Id = String;
    type Metadata = serde_json::Value;
    type Position = i64;

    fn decode_event<E>(
        &self,
        stored: &event::Envelope<String, i64, serde_json::Value, serde_json::Value>,
    ) -> Result<E, sqlx::Error>
    where
        E: DomainEvent + DeserializeOwned,
    {
        serde_json::from_value(stored.data.clone())
            .map_err(|error| sqlx::Error::Decode(error.into()))
    }

    async fn stream_version<'a>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a String,
    ) -> Result<Option<i64>, sqlx::Error> {
        todo!("the position of the stream's last event")
    }

    async fn commit_events<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a String,
        events: NonEmpty<E>,
        metadata: &'a serde_json::Value,
    ) -> Result<event::Committed<i64, ()>, event::CommitError<sqlx::Error>>
    where
        E: event::Kind + Serialize + Send + Sync + 'a,
    {
        todo!("insert every event, or none")
    }

    async fn commit_events_optimistic<'a, E>(
        &'a self,
        aggregate_kind: &'a str,
        aggregate_id: &'a String,
        expected_version: Option<i64>,
        events: NonEmpty<E>,
        metadata: &'a serde_json::Value,
    ) -> Result<event::Committed<i64, ()>, event::OptimisticCommitError<i64, sqlx::Error>>
    where
        E: event::Kind + Serialize + Send + Sync + 'a,
    {
        todo!("the same, but only if the stream is at `expected_version`")
    }

    fn load_events(
        &self,
        filters: &[event::Filter<String, i64>],
    ) -> impl Stream<
        Item = Result<
            event::Envelope<String, i64, serde_json::Value, serde_json::Value>,
            sqlx::Error,
        >,
    > + Send {
        let mut query = select_events(filters);
        async_stream::try_stream! {
            for await row in query.build().fetch(&self.pool) {
                yield to_envelope(&row?)?;
            }
        }
    }
}

/// `WHERE (event_kind = .. AND position > ..) OR (..) ORDER BY position`
fn select_events(filters: &[event::Filter<String, i64>]) -> sqlx::QueryBuilder<sqlx::Postgres> {
    todo!()
}
// ANCHOR_END: store

fn to_envelope(
    row: &sqlx::postgres::PgRow,
) -> Result<event::Envelope<String, i64, serde_json::Value, serde_json::Value>, sqlx::Error> {
    todo!()
}
