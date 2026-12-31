-- SPDX-License-Identifier: AGPL-3.0-only
-- Clotho's rebuildable view of the canonical ledger. Nothing here is the only copy.
-- A stream is the SHA-256 digest of its owner, since an owner can exceed the
-- B-tree tuple limit.
CREATE SCHEMA psyche_clotho;

CREATE TABLE psyche_clotho.migrations (version integer PRIMARY KEY);

-- The row a writer locks. No other engine and no other stream waits for it.
CREATE TABLE psyche_clotho.marks (
    seat bigint NOT NULL,
    stream bytea NOT NULL CHECK (octet_length(stream) = 32),
    record bigint NOT NULL DEFAULT 0,
    withdrawal bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (seat, stream)
);

-- Sections: setting, space, events.
-- The value is JSON kept as text, so it reads back byte for byte.
CREATE TABLE psyche_clotho.entries (
    seat bigint NOT NULL,
    stream bytea NOT NULL,
    section text NOT NULL,
    key text COLLATE "C" NOT NULL,
    value text NOT NULL,
    PRIMARY KEY (seat, stream, section, key),
    FOREIGN KEY (seat, stream) REFERENCES psyche_clotho.marks ON DELETE CASCADE
);
ALTER TABLE psyche_clotho.entries ALTER COLUMN value SET STATISTICS 0;

-- An unset setting matches no row, also on a reused connection.
ALTER TABLE psyche_clotho.entries ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_clotho.entries FORCE ROW LEVEL SECURITY;
CREATE POLICY one_stream ON psyche_clotho.entries USING (
    seat::text = nullif(current_setting('psyche_clotho.seat', true), '')
    AND encode(stream, 'hex') = nullif(current_setting('psyche_clotho.stream', true), '')
);
