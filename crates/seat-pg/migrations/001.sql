-- SPDX-License-Identifier: MIT
CREATE TABLE psyche_seat.seats (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text UNIQUE NOT NULL,
    fence bigint NOT NULL DEFAULT 0,
    last_record bigint NOT NULL DEFAULT 0,
    last_fall bigint NOT NULL DEFAULT 0
);

CREATE TABLE psyche_seat.engines (
    seat bigint NOT NULL REFERENCES psyche_seat.seats,
    engine text NOT NULL,
    generation bigint NOT NULL,
    running boolean NOT NULL,
    PRIMARY KEY (seat, engine)
);

-- Caller-supplied u64 times, leases and revisions are stored as 64 bits.
-- Only the Rust adapter orders them. Seat-generated cursors use positive bigint.
CREATE TABLE psyche_seat.attempts (
    seat bigint NOT NULL, engine text NOT NULL, owner text[] NOT NULL, key text NOT NULL,
    generation bigint NOT NULL, fence bigint NOT NULL,
    until_ms bigint NOT NULL, hold_ms bigint NOT NULL, tries bigint NOT NULL,
    basis text[] NOT NULL, revisions bigint[] NOT NULL, seen bigint,
    PRIMARY KEY (seat, engine, owner, key),
    FOREIGN KEY (seat, engine) REFERENCES psyche_seat.engines
);

CREATE TABLE psyche_seat.streaks (
    seat bigint NOT NULL, engine text NOT NULL, owner text[] NOT NULL,
    keys text[] NOT NULL CHECK (cardinality(keys) BETWEEN 1 AND 3),
    PRIMARY KEY (seat, engine, owner),
    FOREIGN KEY (seat, engine) REFERENCES psyche_seat.engines
);

CREATE TABLE psyche_seat.completions (
    seat bigint NOT NULL, engine text NOT NULL, owner text[] NOT NULL, key text NOT NULL,
    cursor bigint NOT NULL, receipt bigint[] NOT NULL,
    PRIMARY KEY (seat, engine, owner, key),
    UNIQUE (seat, engine, owner, cursor),
    FOREIGN KEY (seat, engine) REFERENCES psyche_seat.engines
);

CREATE TABLE psyche_seat.sources (
    seat bigint NOT NULL REFERENCES psyche_seat.seats, id text NOT NULL,
    revision bigint NOT NULL, fallen bigint,
    PRIMARY KEY (seat, id)
);
CREATE UNIQUE INDEX ON psyche_seat.sources (seat, fallen) WHERE fallen IS NOT NULL;

CREATE TABLE psyche_seat.records (
    seat bigint NOT NULL, seq bigint NOT NULL,
    engine text NOT NULL, owner text[] NOT NULL, key text NOT NULL,
    kind text NOT NULL, at_ms bigint NOT NULL, body text NOT NULL,
    parents text[] NOT NULL, revisions bigint[] NOT NULL,
    PRIMARY KEY (seat, seq),
    FOREIGN KEY (seat, engine, owner, key) REFERENCES psyche_seat.completions
);
CREATE INDEX ON psyche_seat.records (seat, engine, owner, seq);

-- Only made_from participates in withdrawal, never the step's basis.
CREATE TABLE psyche_seat.edges (
    seat bigint NOT NULL, parent text NOT NULL, child bigint NOT NULL,
    PRIMARY KEY (seat, parent, child),
    FOREIGN KEY (seat, child) REFERENCES psyche_seat.records,
    FOREIGN KEY (seat, parent) REFERENCES psyche_seat.sources
);
