//! Waking subscribers when events are committed.
//!
//! This only reduces latency. Subscribers also poll, so a lost or late wake-up
//! delays an event but never loses it.

use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
};
use tokio::sync::watch;

/// `LISTEN/NOTIFY` channel used to wake live subscribers.
pub const NOTIFY_CHANNEL: &str = "sourcery_events";

/// How long to gather commits before announcing them together.
const ANNOUNCE_DELAY: Duration = Duration::from_millis(5);

/// How long to wait before replacing a broken listener connection.
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// Announces commits to subscribers in every process, and wakes the subscribers
/// in this one.
pub struct Wakeups {
    pool: PgPool,
    /// Whether an announcement is already on its way.
    pending: AtomicBool,
    /// Wakes this process's subscribers. Set by the first of them.
    listener: OnceLock<watch::Receiver<()>>,
}

impl Wakeups {
    pub const fn new(pool: PgPool) -> Self {
        Self {
            pool,
            pending: AtomicBool::new(false),
            listener: OnceLock::new(),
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

    /// Subscribe to announcements. Those that arrive while the receiver is busy
    /// are merged into one.
    ///
    /// All receivers share one connection, opened outside the pool so that
    /// subscriptions cannot use up the connections that commits need.
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.listener
            .get_or_init(|| {
                let (sender, receiver) = watch::channel(());
                let options = self.pool.connect_options();
                tokio::spawn(async move {
                    // Closed once the store and all its subscribers are gone.
                    tokio::select! {
                        () = sender.closed() => {}
                        () = listen(&options, &sender) => {}
                    }
                });
                receiver
            })
            .clone()
    }
}

/// Forward announcements to `sender`, reconnecting whenever the connection
/// fails.
async fn listen(options: &PgConnectOptions, sender: &watch::Sender<()>) {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(options.clone());
    loop {
        let result: Result<(), sqlx::Error> = async {
            let mut listener = PgListener::connect_with(&pool).await?;
            listener.listen(NOTIFY_CHANNEL).await?;
            loop {
                listener.recv().await?;
                sender.send_replace(());
            }
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "lost the listener connection; polling until it is back");
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}
