-- SPDX-License-Identifier: AGPL-3.0-only
CREATE TABLE psyche_seat.seats (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text NOT NULL,
    fence bigint NOT NULL DEFAULT 0,
    last_record bigint NOT NULL DEFAULT 0,
    last_fall bigint NOT NULL DEFAULT 0
);
-- Arbitrary engine input can exceed the B-tree tuple limit. Hash indexes
-- locate candidates, equality rechecks the complete value. Bootstrap holds
-- the migration lock and all other writers hold the seat row for uniqueness.
CREATE INDEX ON psyche_seat.seats USING hash (name);

CREATE TABLE psyche_seat.engines (
    seat bigint NOT NULL REFERENCES psyche_seat.seats,
    engine text NOT NULL,
    generation bigint NOT NULL,
    running boolean NOT NULL
);
CREATE INDEX ON psyche_seat.engines (seat);

-- Caller-supplied u64 times, leases and revisions are stored as 64 bits.
-- Only the Rust adapter orders them. Seat-generated cursors use positive bigint.
CREATE TABLE psyche_seat.attempts (
    seat bigint NOT NULL, engine text NOT NULL, owner text[] NOT NULL, key text NOT NULL,
    generation bigint NOT NULL, fence bigint NOT NULL,
    until_ms bigint NOT NULL, hold_ms bigint NOT NULL, tries bigint NOT NULL,
    basis text[] NOT NULL, revisions bigint[] NOT NULL, seen bigint,
    FOREIGN KEY (seat) REFERENCES psyche_seat.seats
);
CREATE INDEX ON psyche_seat.attempts USING hash (key);

CREATE TABLE psyche_seat.streaks (
    seat bigint NOT NULL, engine text NOT NULL, owner text[] NOT NULL,
    keys text[] NOT NULL CHECK (cardinality(keys) BETWEEN 1 AND 3),
    FOREIGN KEY (seat) REFERENCES psyche_seat.seats
);
CREATE INDEX ON psyche_seat.streaks (seat);

CREATE TABLE psyche_seat.completions (
    seat bigint NOT NULL, engine text NOT NULL, owner text[] NOT NULL, key text NOT NULL,
    cursor bigint NOT NULL, receipt bigint[] NOT NULL,
    PRIMARY KEY (seat, cursor),
    FOREIGN KEY (seat) REFERENCES psyche_seat.seats
);
CREATE INDEX ON psyche_seat.completions USING hash (key);

CREATE TABLE psyche_seat.sources (
    seat bigint NOT NULL REFERENCES psyche_seat.seats, id text NOT NULL,
    revision bigint NOT NULL, fallen bigint
);
CREATE INDEX ON psyche_seat.sources USING hash (id);
CREATE UNIQUE INDEX ON psyche_seat.sources (seat, fallen) WHERE fallen IS NOT NULL;

CREATE TABLE psyche_seat.records (
    seat bigint NOT NULL, seq bigint NOT NULL,
    engine text NOT NULL, owner text[] NOT NULL, key text NOT NULL,
    kind text NOT NULL, at_ms bigint NOT NULL, body text NOT NULL,
    parents text[] NOT NULL, revisions bigint[] NOT NULL,
    PRIMARY KEY (seat, seq),
    FOREIGN KEY (seat) REFERENCES psyche_seat.seats
);

-- Only made_from participates in withdrawal, never the step's basis.
CREATE TABLE psyche_seat.edges (
    seat bigint NOT NULL, parent text NOT NULL, child bigint NOT NULL,
    FOREIGN KEY (seat, child) REFERENCES psyche_seat.records
);
CREATE INDEX ON psyche_seat.edges USING hash (parent);
