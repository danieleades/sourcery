# Running on PostgreSQL

Two things about the server can hold up [subscriptions](subscriptions.md) and reactors that use the PostgreSQL store: transactions that stay open for a long time, and backups restored into a new server.

Both come from how events are ordered. PostgreSQL gives each writing transaction an ID from a counter shared by the whole server, and the store saves that ID with each event, in `es_events.xid`. Subscriptions deliver events in order of transaction ID.

## Long Transactions

**A transaction that stays open delays every subscription and reactor until it ends, even if it has nothing to do with events.** No events are lost, and they are delivered soon after it ends.

This is deliberate. A transaction can write an event and commit it after later transactions have already committed theirs. A subscription that had moved on to those later events would never see it. The store can't tell which open transactions are going to write events, so it holds back every event that is newer than the oldest one still open.

While events are held back:

- Read models fed by subscriptions fall behind, and reactors react late.
- `wait_for` and `read_after` wait too, so give them a timeout.
- **A subscription's `start()` may not return**, because it waits for every matching event that is already committed, including any that are held back. A long transaction can therefore keep your application from starting. Give `start()` a timeout, and a reactor's `caught_up()` too.
- Commands, `load`, `load_projection` and `load_projection_with_snapshot` carry on as normal, and see every committed event.

Only a transaction that has been given an ID counts. PostgreSQL assigns one when the transaction first writes something, creates a table (even a temporary one), or locks a row with `SELECT ... FOR UPDATE`. A long query that only reads delays nothing.

The transaction can be in **any database on the same server**.

### Finding the Transaction

This lists the open transactions that have an ID, oldest first. The first one is what subscriptions are waiting for:

```sql
SELECT pid, datname, usename, application_name, state,
       now() - xact_start AS running_for, query
FROM pg_stat_activity
WHERE backend_xid IS NOT NULL
ORDER BY age(backend_xid) DESC;
```

Run it as a superuser or a member of `pg_monitor`, as other users can't see the details of each other's sessions. A state of `idle in transaction` means that the application began a transaction and hasn't finished it. `SELECT pg_terminate_backend(<pid>)` ends the session and rolls the transaction back.

If you use two-phase commit, a prepared transaction also holds events back, and doesn't appear in that list. Look for it separately:

```sql
SELECT gid, database, owner, now() - prepared AS age
FROM pg_prepared_xacts
ORDER BY age(transaction) DESC;
```

### Limiting the Delay

- **End forgotten transactions.** [`idle_in_transaction_session_timeout`](https://www.postgresql.org/docs/current/runtime-config-client.html#GUC-IDLE-IN-TRANSACTION-SESSION-TIMEOUT) closes a session that sits idle inside a transaction. It is off by default. You can set it for one role:

  ```sql
  ALTER ROLE my_app SET idle_in_transaction_session_timeout = '30s';
  ```

- **Limit busy transactions.** That setting doesn't affect a transaction that is still working. From PostgreSQL 17, `transaction_timeout` limits both kinds.
- **Split up long jobs.** Commit migrations and bulk updates in batches.
- **Move long jobs to a different server.** A different database on the same server doesn't help, because transaction IDs are shared by the whole server.

## Restoring a Backup

**Restoring a logical backup into a new server can make subscriptions and reactors hold back old events and skip new ones.** This affects `pg_dump`, logical replication, and upgrades that use either.

The restored events keep their transaction IDs, but a new server starts counting from a low number. Until it catches up:

- Restored events with higher IDs look as if they are still being written, and are held back.
- New events get lower IDs than the restored ones. A subscription or reactor that resumes from a saved checkpoint is already past them, so it **never** sees them. `load_projection_with_snapshot` misses them too.

Loading aggregates and `load_projection` don't use transaction IDs, so they aren't affected.

Physical copies keep the counter, so they don't have this problem. They include `pg_basebackup` and in-place upgrades with `pg_upgrade`.

### Checking a Restored Server

Run this after restoring, and **before** your application writes anything:

```sql
SELECT max(xid) >= pg_snapshot_xmax(pg_current_snapshot())::text::bigint AS behind
FROM es_events;
```

If `behind` is true, move the counter past the restored events before you start the application. With logical replication, stop replicating first. This uses up transaction IDs, one at a time, until the server has caught up:

```sql
DO $$
DECLARE
    target BIGINT := (SELECT max(xid) FROM es_events);
BEGIN
    WHILE pg_current_xact_id()::text::bigint < target LOOP
        COMMIT;
    END LOOP;
END $$;
```

Run it on its own, not inside a transaction. It changes no data, and saved checkpoints stay valid, so reactors carry on from where they were. The time it takes depends on how far behind the server is, so try it on a test restore first.

Do this before any new events are written. Afterwards the check may say that all is well, but events that were already skipped stay skipped.

## Next

[Custom Stores](custom-stores.md) — Implementing your own persistence layer
