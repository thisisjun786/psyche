-- SPDX-License-Identifier: AGPL-3.0-only
-- The conversations themselves. These rows are the only copy, so a backup holds
-- them and no engine may drop or rebuild them.
-- `store` is the journal of one installation. `owner` is the SHA-256 digest of
-- product, person and agent in hex, and `session` names all of it in JSON.
CREATE TABLE psyche_session.sessions (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    store text NOT NULL CHECK (store <> ''),
    owner text NOT NULL CHECK (length(owner) = 64),
    name text COLLATE "C" NOT NULL,
    session text NOT NULL,
    title text,
    -- Rises with each opening for writing. A writer with an older one is refused.
    fence bigint NOT NULL DEFAULT 0,
    -- The sequence number of the last line.
    last bigint NOT NULL DEFAULT 0,
    -- Rises with each change of any line, so a reader can tell two states apart.
    edition bigint NOT NULL DEFAULT 0,
    -- A file journal that came in here had a damaged end, which may have held a
    -- confirmed action.
    doubtful_tail bigint,
    UNIQUE (store, owner, name)
);

-- One JSON text for each line, kept byte for byte. Deleted words leave their line
-- in place, so the numbers have no gaps.
CREATE TABLE psyche_session.lines (
    session bigint NOT NULL REFERENCES psyche_session.sessions,
    seq bigint NOT NULL CHECK (seq > 0),
    body text NOT NULL,
    PRIMARY KEY (session, seq)
);
ALTER TABLE psyche_session.sessions ALTER COLUMN title SET STATISTICS 0;
ALTER TABLE psyche_session.lines ALTER COLUMN body SET STATISTICS 0;

-- A connection reads and writes one owner of one store at a time, and an unset
-- name matches none. A backup names every store.
ALTER TABLE psyche_session.sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_session.sessions FORCE ROW LEVEL SECURITY;
CREATE POLICY one_owner ON psyche_session.sessions USING (
    (store = nullif(current_setting('psyche_session.store', true), '')
     AND owner = nullif(current_setting('psyche_session.owner', true), ''))
    OR current_setting('psyche_session.every_store', true) = 'on'
);
ALTER TABLE psyche_session.lines ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_session.lines FORCE ROW LEVEL SECURITY;
CREATE POLICY one_owner ON psyche_session.lines USING (
    EXISTS (SELECT FROM psyche_session.sessions s WHERE s.id = lines.session)
);
