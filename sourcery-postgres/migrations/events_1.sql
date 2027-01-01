-- Don't change this file, as databases record its checksum. Add another one.

-- The last position of each aggregate, for optimistic concurrency.
CREATE TABLE IF NOT EXISTS es_streams (
    aggregate_kind TEXT NOT NULL,
    aggregate_id   TEXT NOT NULL,
    last_position  BIGINT NULL,
    PRIMARY KEY (aggregate_kind, aggregate_id)
);

CREATE TABLE IF NOT EXISTS es_events (
    position       BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    event_id       UUID NOT NULL DEFAULT gen_random_uuid(),
    aggregate_kind TEXT NOT NULL,
    aggregate_id   TEXT NOT NULL,
    event_kind     TEXT NOT NULL,
    data           JSONB NOT NULL,
    metadata       JSONB NOT NULL,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS es_events_by_kind_and_position
    ON es_events (event_kind, position);

CREATE INDEX IF NOT EXISTS es_events_by_stream_and_position
    ON es_events (aggregate_kind, aggregate_id, position);
