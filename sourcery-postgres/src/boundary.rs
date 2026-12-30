//! Working out which events are final.
//!
//! # The problem
//!
//! An event gets its position when it is *inserted*, but only becomes visible
//! when its transaction *commits*. So a transaction can take position 5 and
//! still be running when another commits position 6. A subscription that moved
//! on to 6 would never see 5, and couldn't tell that anything was missing.
//!
//! # The solution
//!
//! A subscription observes the database again and again. Each time, it notes
//! the highest visible position, and which transactions are writing events.
//! Then:
//!
//! > A transaction that wasn't writing in the previous observation can only
//! > commit positions above the highest one that was visible in it.
//!
//! That position is the transaction's *floor*. It keeps the same floor for as
//! long as it runs. Everything up to the lowest floor is final, or everything
//! visible if nothing is writing.
//!
//! For example, `b` can't commit position 5 or below, because it wasn't writing
//! when 5 was already visible:
//!
//! | Observation | Highest visible | Writing (floor) | Final up to |
//! |-------------|-----------------|------------------|-------------|
//! | 1           | 5               |                  | 5           |
//! | 2           | 7               | `b` (5)          | 5           |
//! | 3           | 9               | `b` (5), `c` (7) | 5           |
//! | 4           | 9               | `c` (7)          | 7           |
//! | 5           | 10              |                  | 10          |
//!
//! A transaction that is already writing in the first observation could have
//! taken any position, so nothing is final until it ends.
//!
//! # Why it holds
//!
//! It relies on three properties of Postgres:
//!
//! 1. Inserting into a table takes a lock on it before any position is
//!    assigned, and the transaction keeps the lock until it ends. These locks
//!    don't make writers wait for each other. The view `pg_locks` lists who
//!    holds one, including anyone who inserts with plain SQL.
//! 2. Positions are assigned in increasing order, because the sequence behind
//!    them doesn't cache any (the default).
//! 3. When a transaction commits, its events become visible before its locks
//!    are released. So once it is no longer listed, any later query sees them.
//!
//! All of this is only true within one server. A replica doesn't list the
//! writers on its primary, and may not have received all their events yet. So
//! an observation and the events it allows to be read must come from the same
//! connection.
//!
//! The extension `pg_incremental` relies on the same properties, but waits for
//! writers inside the server.

use std::{collections::HashMap, time::Duration};

use sqlx::PgConnection;

use crate::{Error, subscription::Checkpoint};

/// How soon to observe again while events are held back. It doubles each time
/// that doesn't help, up to [`POLL_INTERVAL`].
const RECHECK_DELAY: Duration = Duration::from_millis(5);

/// How often to look for new events if nothing announces them.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// What the database looks like at one moment.
#[derive(Debug)]
pub struct Observation {
    /// The highest visible position.
    latest: Option<Checkpoint>,
    writers: Vec<Writer>,
}

/// A transaction that is writing events.
#[derive(Debug)]
struct Writer {
    id: TransactionId,
    /// Whether it has been prepared, for two-phase commit. Unlike others, it
    /// survives a restart of the server, but gets a new id. So it can look new
    /// when it isn't.
    is_prepared: bool,
}

/// Postgres calls it a virtual transaction id.
#[derive(Debug, PartialEq, Eq, Hash)]
struct TransactionId(String);

impl Observation {
    pub async fn read(connection: &mut PgConnection) -> Result<Self, Error> {
        // This must be a single statement. Which events it sees is fixed before
        // it runs, so `latest` is always older than the list of writers. The
        // other way round, a transaction could start writing in between and be
        // missed.
        let (is_replica, latest, writers): (_, Option<i64>, Vec<(String, bool)>) = sqlx::query_as(
            r"
            SELECT pg_is_in_recovery(),
                   (SELECT max(position) FROM es_events),
                   ARRAY(
                       SELECT (virtualtransaction, pid IS NULL)
                       FROM pg_locks
                       WHERE locktype = 'relation'
                         AND database = (
                             SELECT oid FROM pg_database WHERE datname = current_database()
                         )
                         AND relation = 'es_events'::regclass
                         AND mode = 'RowExclusiveLock'
                         AND granted
                   )
            ",
        )
        .fetch_one(connection)
        .await?;

        // A replica only lists its own locks, not those of the primary.
        if is_replica {
            return Err(Error::ReadReplica);
        }
        let writers = writers
            .into_iter()
            .map(|(id, is_prepared)| Writer {
                id: TransactionId(id),
                is_prepared,
            })
            .collect();
        Ok(Self {
            latest: latest.map(Checkpoint),
            writers,
        })
    }
}

/// Keeps track of which events are final.
#[derive(Debug, Default)]
pub struct Boundary {
    /// The highest position that was visible in the last observation.
    latest: Option<Checkpoint>,
    /// The floor of each transaction that was writing in the last observation:
    /// it can only commit positions above this.
    floors: HashMap<TransactionId, Option<Checkpoint>>,
    /// How many observations in a row haven't settled any of the events that
    /// are held back.
    rechecks: u32,
}

impl Boundary {
    pub fn update(&mut self, now: Observation) {
        let settled = self.settled();
        let was_holding_back = self.is_holding_back();
        let floors = now
            .writers
            .into_iter()
            .map(|Writer { id, is_prepared }| {
                // Another transaction may have had the same id before. That's
                // safe, as an older floor is never higher.
                let floor = match self.floors.get(&id) {
                    Some(floor) => *floor,
                    // It could be any of the earlier writers.
                    None if is_prepared => settled,
                    None => self.latest,
                };
                (id, floor)
            })
            .collect();

        self.floors = floors;
        self.latest = now.latest;
        self.rechecks = if was_holding_back && self.settled() <= settled {
            self.rechecks.saturating_add(1)
        } else {
            0
        };
    }

    /// The last position that is final: no event can appear at or before it any
    /// more, and any query on the same server sees all that did.
    pub fn settled(&self) -> Option<Checkpoint> {
        self.floors.values().copied().min().unwrap_or(self.latest)
    }

    /// Whether some visible events aren't final yet.
    fn is_holding_back(&self) -> bool {
        self.settled() < self.latest
    }

    /// How long to wait before observing again, unless new events are announced
    /// sooner.
    pub fn next_check(&self) -> Duration {
        if !self.is_holding_back() {
            return POLL_INTERVAL;
        }
        RECHECK_DELAY
            .saturating_mul(2_u32.saturating_pow(self.rechecks))
            .min(POLL_INTERVAL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After a restart, the ids of prepared transactions start with `-1/`.
    fn observe(latest: i64, writers: &[&str]) -> Observation {
        let writers = writers.iter().map(|id| Writer {
            id: TransactionId((*id).to_string()),
            is_prepared: id.starts_with("-1/"),
        });
        Observation {
            latest: Some(Checkpoint(latest)),
            writers: writers.collect(),
        }
    }

    /// What is settled after each observation.
    fn settled_after<const N: usize>(observations: [Observation; N]) -> [Option<i64>; N] {
        let mut boundary = Boundary::default();
        observations.map(|observation| {
            boundary.update(observation);
            boundary.settled().map(|checkpoint| checkpoint.0)
        })
    }

    #[test]
    fn follows_the_example_in_the_docs() {
        let settled = settled_after([
            observe(5, &[]),
            observe(7, &["b"]),
            observe(9, &["b", "c"]),
            observe(9, &["c"]),
            observe(10, &[]),
        ]);
        assert_eq!(settled, [5, 5, 5, 7, 10].map(Some));
    }

    #[test]
    fn nothing_is_final_until_the_first_writers_end() {
        let settled = settled_after([
            observe(5, &["a", "b"]),
            observe(6, &["b", "c"]),
            observe(7, &["c"]),
        ]);
        assert_eq!(settled, [None, None, Some(5)]);
    }

    #[test]
    fn progresses_while_there_are_always_writers() {
        let settled = settled_after([
            observe(1, &["a"]),
            observe(2, &["b"]),
            observe(3, &["c"]),
            observe(4, &["d"]),
        ]);
        assert_eq!(settled, [None, Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn a_prepared_transaction_keeps_its_floor_after_a_restart() {
        let settled = settled_after([
            observe(5, &[]),
            observe(6, &["a"]),
            observe(7, &["-1/741"]),
            observe(8, &["-1/741", "b"]),
            observe(9, &["b"]),
        ]);
        assert_eq!(settled, [5, 5, 5, 5, 7].map(Some));
    }

    #[test]
    fn checks_less_often_the_longer_events_are_held_back() {
        let mut boundary = Boundary::default();
        let mut delay_after = |observation| {
            boundary.update(observation);
            boundary.next_check().as_millis()
        };

        // However long it has been idle, and even if something is being
        // written, there is no hurry until an event is held back.
        for _ in 0..8 {
            assert_eq!(delay_after(observe(5, &[])), 250);
        }
        assert_eq!(delay_after(observe(5, &["a"])), 250);

        let delays = [(); 8].map(|()| delay_after(observe(6, &["a"])));
        assert_eq!(delays, [5, 10, 20, 40, 80, 160, 250, 250]);

        // The next writers are probably quick again.
        assert_eq!(delay_after(observe(7, &["b"])), 5);
    }
}
