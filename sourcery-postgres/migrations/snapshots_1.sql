-- Don't change this file, as databases record its checksum. Add another one.

-- Aggregate snapshots.
CREATE TABLE IF NOT EXISTS es_snapshots (
    kind       TEXT NOT NULL,
    id         TEXT NOT NULL,
    position   BIGINT NOT NULL,
    data       JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, id)
);

-- Projection snapshots, and reactor checkpoints.
CREATE TABLE IF NOT EXISTS es_checkpoints (
    kind       TEXT NOT NULL,
    id         TEXT NOT NULL,
    position   BIGINT NOT NULL,
    data       JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, id)
);
