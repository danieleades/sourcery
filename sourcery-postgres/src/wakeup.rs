//! Waking subscribers when events are committed.
//!
//! This only reduces latency. Subscribers also poll, so a lost or late wake-up
//! delays an event but never loses it.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use sqlx::PgPool;

/// `LISTEN/NOTIFY` channel used to wake live subscribers.
pub const NOTIFY_CHANNEL: &str = "sourcery_events";

/// How long to gather commits before announcing them together.
const ANNOUNCE_DELAY: Duration = Duration::from_millis(5);

/// Announces commits to subscribers in every process.
pub struct Wakeups {
    pool: PgPool,
    /// Whether an announcement is already on its way.
    pending: AtomicBool,
}

impl Wakeups {
    pub const fn new(pool: PgPool) -> Self {
        Self {
            pool,
            pending: AtomicBool::new(false),
        }
    }

    /// Announce a commit, without making the caller wait.
    ///
    /// `NOTIFY` holds a database-wide lock while its transaction commits.
    /// Inside the event transaction, that would let only one commit through at
    /// a time. Instead it runs separately, once for all the commits made
    /// meanwhile.
    pub fn announce(self: &Arc<Self>) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(ANNOUNCE_DELAY).await;
            let connection = this.pool.acquire().await;
            // Cleared before notifying, so a commit that lands during the
            // notification schedules another.
            this.pending.store(false, Ordering::Release);

            let result = match connection {
                Ok(mut connection) => {
                    sqlx::query("SELECT pg_notify($1, '')")
                        .bind(NOTIFY_CHANNEL)
                        .execute(&mut *connection)
                        .await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::debug!(%error, "failed to announce events; subscribers will poll");
            }
        });
    }
}
