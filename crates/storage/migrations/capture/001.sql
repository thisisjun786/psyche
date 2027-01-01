-- SPDX-License-Identifier: AGPL-3.0-only
-- Originals of what was on a screen or heard by a device, and the time they
-- cover (crates/capture). They have no expiry date. PostgreSQL compresses long
-- text by itself, and large files stand in the large-file store.

-- One row holds all there is of an original, so a plain DELETE removes it.
CREATE TABLE psyche_capture.originals (
    -- Whose it is. Every agent of that person reads the same originals.
    product text COLLATE "C" NOT NULL,
    person text COLLATE "C" NOT NULL,
    id text COLLATE "C" NOT NULL,
    device text NOT NULL,
    kind text NOT NULL,
    began timestamptz NOT NULL,
    ended timestamptz NOT NULL CHECK (ended >= began),
    app text,
    title text,
    address text,
    -- The host of the address, for the index.
    site text,
    body text NOT NULL,
    -- JSON as the device wrote it.
    detail text,
    -- [{"sha256", "size", "mime", "name"}] in the bucket `files`.
    files jsonb NOT NULL,
    PRIMARY KEY (product, person, id)
);
CREATE INDEX by_time ON psyche_capture.originals (product, person, began, id);
CREATE INDEX by_end ON psyche_capture.originals (product, person, ended);
CREATE INDEX by_app ON psyche_capture.originals (product, person, app, began, id)
    WHERE app IS NOT NULL;
CREATE INDEX by_site ON psyche_capture.originals (product, person, site, began, id)
    WHERE site IS NOT NULL;

-- When a device was capturing, also while nothing happened. Without it a quiet
-- hour looks like an hour that nobody captured.
CREATE TABLE psyche_capture.coverage (
    product text COLLATE "C" NOT NULL,
    person text COLLATE "C" NOT NULL,
    device text COLLATE "C" NOT NULL,
    kind text NOT NULL,
    began timestamptz NOT NULL,
    ended timestamptz NOT NULL CHECK (ended >= began),
    PRIMARY KEY (product, person, device, kind, began)
);
