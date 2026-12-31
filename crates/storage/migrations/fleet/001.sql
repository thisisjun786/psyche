-- SPDX-License-Identifier: AGPL-3.0-only
-- The ledger of a hub. Its rules are in crates/fleet, which alone reads the
-- bodies. One hub's writers take the row in "hubs" first, so that no two
-- transactions decide about the same lease.
CREATE TABLE psyche_fleet.hubs (
    name text PRIMARY KEY
);
CREATE TABLE psyche_fleet.records (
    hub text NOT NULL REFERENCES psyche_fleet.hubs,
    kind text NOT NULL CHECK (kind IN ('invite', 'node', 'job', 'gone')),
    id text NOT NULL,
    seq bigint GENERATED ALWAYS AS IDENTITY,
    open boolean NOT NULL,
    body text NOT NULL,
    PRIMARY KEY (hub, kind, id)
);
CREATE INDEX open_records ON psyche_fleet.records (hub, kind, seq) WHERE open;
-- Transitions that the host has not recorded yet.
CREATE TABLE psyche_fleet.receipts (
    hub text NOT NULL REFERENCES psyche_fleet.hubs,
    seq bigint GENERATED ALWAYS AS IDENTITY,
    id text NOT NULL,
    body text NOT NULL,
    PRIMARY KEY (hub, id)
);
CREATE INDEX receipts_in_order ON psyche_fleet.receipts (hub, seq);
