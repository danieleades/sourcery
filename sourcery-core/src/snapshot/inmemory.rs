//! In-memory snapshot store implementation.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use serde::{Serialize, de::DeserializeOwned};

use super::Snapshot;
use crate::snapshot;

/// Error type for in-memory snapshot store.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("serialization error: {0}")]
    Serialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
    #[error("deserialization error: {0}")]
    Deserialization(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

impl Error {
    /// Wrap an underlying serialisation failure.
    fn serialization(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Serialization(Box::new(err))
    }

    /// Wrap an underlying deserialisation failure.
    fn deserialization(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Deserialization(Box::new(err))
    }
}

/// Inner map type: one snapshot per key.
type SnapshotMap<Pos> = HashMap<StoredKey, Snapshot<Pos, serde_json::Value>>;
/// Thread-safe shared handle to the snapshot map.
type SharedSnapshots<Pos> = Arc<RwLock<SnapshotMap<Pos>>>;

/// In-memory snapshot store.
///
/// This is a reference implementation suitable for testing and development.
/// Production systems should implement [`snapshot::Store`] with durable
/// storage.
///
/// Ids are kept in their serde-serialised form, so this single store
/// type serves *any* `Id: Serialize` — including `()` for singleton projections
/// — and one instance can hold snapshots keyed by several different id types at
/// once. This matches the Postgres snapshot store, whose `TEXT` key
/// column is likewise written from a serialised id.
///
/// Id types used as keys must serialise **deterministically and injectively**:
/// equal ids must produce one stable string and distinct ids distinct strings.
/// This holds for all ordinary id types (newtypes over
/// `String`/`Uuid`/integers, tuples, `Vec`, structs, enums, `BTreeMap`). Avoid
/// `HashMap`/`HashSet` fields (iteration order is unstable) and lossy
/// `#[serde(skip)]` in an id.
///
/// Generic over `Pos` to match the `event::Store` position type.
///
/// # Example
///
/// ```ignore
/// use sourcery::{Repository, event, snapshot};
///
/// let repo = Repository::new(event::inmemory::Store::new())
///     .with_snapshots(snapshot::inmemory::Store::new(), snapshot::Policy::Every(100));
/// ```
#[derive(Clone, Debug)]
pub struct Store<Pos> {
    snapshots: SharedSnapshots<Pos>,
}

impl<Pos> Store<Pos> {
    /// Create an empty snapshot store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            snapshots: Arc::default(),
        }
    }
}

impl<Pos> Default for Store<Pos> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id, Pos> snapshot::Store<Id> for Store<Pos>
where
    Id: Serialize + Send + Sync,
    Pos: Clone + Ord + Send + Sync,
{
    type Error = Error;
    type Position = Pos;

    #[tracing::instrument(skip_all, fields(kind = key.kind))]
    async fn load<T>(
        &self,
        key: snapshot::Key<'_, Id>,
    ) -> Result<Option<Snapshot<Pos, T>>, Self::Error>
    where
        T: DeserializeOwned,
    {
        let key = StoredKey::new(key)?;
        let stored = {
            let snapshots = self.snapshots.read().expect("snapshot store lock poisoned");
            snapshots.get(&key).cloned()
        };
        let snapshot = match stored {
            Some(snapshot) => {
                let data = serde_json::from_value(snapshot.data).map_err(Error::deserialization)?;
                Some(Snapshot {
                    position: snapshot.position,
                    data,
                })
            }
            None => None,
        };
        tracing::trace!(found = snapshot.is_some(), "snapshot lookup");
        Ok(snapshot)
    }

    #[tracing::instrument(skip_all, fields(kind = key.kind))]
    async fn save<T>(
        &self,
        key: snapshot::Key<'_, Id>,
        snapshot: Snapshot<Pos, T>,
    ) -> Result<(), Self::Error>
    where
        T: Serialize + Send,
    {
        let key = StoredKey::new(key)?;
        let new = Snapshot {
            position: snapshot.position,
            data: serde_json::to_value(&snapshot.data).map_err(Error::serialization)?,
        };

        self.snapshots
            .write()
            .expect("snapshot store lock poisoned")
            .entry(key)
            .and_modify(|stored| {
                if stored.position < new.position {
                    stored.clone_from(&new);
                }
            })
            .or_insert(new);
        Ok(())
    }
}

/// A [`snapshot::Key`] with its id serialised, so that ids of any type fit in
/// one map.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct StoredKey {
    kind: &'static str,
    revision: snapshot::Revision,
    id: String,
}

impl StoredKey {
    fn new<Id: Serialize>(key: snapshot::Key<'_, Id>) -> Result<Self, Error> {
        let snapshot::Key { kind, revision, id } = key;
        Ok(Self {
            kind,
            revision,
            id: serde_json::to_string(id).map_err(Error::serialization)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::snapshot::{Key, Revision, Store as _};

    fn key<'a, Id>(kind: &'static str, id: &'a Id) -> Key<'a, Id> {
        Key {
            kind,
            revision: Revision::default(),
            id,
        }
    }

    const fn snapshot(position: u64, data: &str) -> Snapshot<u64, &str> {
        Snapshot { position, data }
    }

    #[tokio::test]
    async fn load_returns_none_for_missing() {
        let store = Store::<u64>::new();
        let result: Option<Snapshot<u64, String>> =
            store.load(key("test", &"id".to_string())).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn save_keeps_the_latest_position() {
        let store = Store::<u64>::new();
        let id = "test-id".to_string();

        for (position, data, expected) in [
            (10, "first", (10, "first")),
            (5, "older", (10, "first")),
            (10, "same", (10, "first")),
            (11, "newer", (11, "newer")),
        ] {
            store
                .save(key("test", &id), snapshot(position, data))
                .await
                .unwrap();
            let loaded: Snapshot<u64, String> =
                store.load(key("test", &id)).await.unwrap().unwrap();
            assert_eq!((loaded.position, loaded.data.as_str()), expected);
        }
    }

    #[tokio::test]
    async fn revisions_are_separate() {
        let store = Store::<u64>::new();
        let old = key("test", &());
        let new = Key {
            revision: Uuid::max().into(),
            ..old
        };

        // The position check must not apply across revisions.
        store.save(old, snapshot(10, "old")).await.unwrap();
        assert!(store.load::<String>(new).await.unwrap().is_none());
        store.save(new, snapshot(5, "new")).await.unwrap();

        for (key, expected) in [(old, "old"), (new, "new")] {
            let loaded = store.load::<String>(key).await.unwrap().unwrap();
            assert_eq!(loaded.data, expected);
        }
    }

    #[tokio::test]
    async fn one_store_serves_multiple_key_types() {
        // A single key-generic store holds snapshots keyed by `String`, `()`,
        // and an integer at once, without collision.
        let store = Store::<u64>::new();
        let s1 = "s1".to_string();

        store
            .save(key("agg", &s1), snapshot(1, "string"))
            .await
            .unwrap();
        store
            .save(key("one", &()), snapshot(2, "unit"))
            .await
            .unwrap();
        store
            .save(key("agg", &7u32), snapshot(3, "int"))
            .await
            .unwrap();

        let by_string: Snapshot<u64, String> = store.load(key("agg", &s1)).await.unwrap().unwrap();
        let by_unit: Snapshot<u64, String> = store.load(key("one", &())).await.unwrap().unwrap();
        let by_int: Snapshot<u64, String> = store.load(key("agg", &7u32)).await.unwrap().unwrap();

        assert_eq!(by_string.data, "string");
        assert_eq!(by_unit.data, "unit");
        assert_eq!(by_int.data, "int");
    }
}
