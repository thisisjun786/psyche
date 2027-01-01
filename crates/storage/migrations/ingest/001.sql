-- SPDX-License-Identifier: AGPL-3.0-only
-- Messages that were read in, as originals. Nothing here expires. Times are
-- milliseconds since the epoch, as everywhere in Psyche.

-- A mailbox or sign-in of one person, and where its reader goes on.
CREATE TABLE psyche_ingest.accounts (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    holder text NOT NULL,
    connector text NOT NULL,
    account text NOT NULL,
    cursor text,
    UNIQUE (holder, connector, account)
);

-- `covered` holds the stretches of time that were read to the end.
CREATE TABLE psyche_ingest.rooms (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    account bigint NOT NULL REFERENCES psyche_ingest.accounts,
    room text NOT NULL,
    name text,
    excluded boolean NOT NULL DEFAULT false,
    covered int8multirange NOT NULL DEFAULT '{}',
    UNIQUE (account, room)
);

-- `latest` is the version that stands at the source now.
CREATE TABLE psyche_ingest.messages (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    room bigint NOT NULL REFERENCES psyche_ingest.rooms,
    message text NOT NULL,
    sent_ms bigint NOT NULL,
    latest integer NOT NULL,
    UNIQUE (room, message)
);
CREATE INDEX by_time ON psyche_ingest.messages (room, sent_ms, id);

-- An edit or a deletion at the source adds a row and changes none.
CREATE TABLE psyche_ingest.versions (
    message bigint NOT NULL REFERENCES psyche_ingest.messages,
    version integer NOT NULL,
    at_ms bigint NOT NULL,
    read_ms bigint NOT NULL,
    deleted boolean NOT NULL,
    sender text,
    sender_name text,
    reply_to text,
    body text,
    raw text,
    PRIMARY KEY (message, version),
    CHECK (deleted = (body IS NULL) AND deleted = (sender IS NULL))
);

-- The bytes are in the store for large files. Without a hash nobody brought them.
CREATE TABLE psyche_ingest.attachments (
    message bigint NOT NULL,
    version integer NOT NULL,
    position integer NOT NULL,
    name text NOT NULL,
    media_type text NOT NULL,
    sha256 text,
    size bigint,
    PRIMARY KEY (message, version, position),
    FOREIGN KEY (message, version) REFERENCES psyche_ingest.versions,
    CHECK ((sha256 IS NULL) = (size IS NULL))
);

-- The owner of the tables lets a login use the originals of one person.
CREATE TABLE psyche_ingest.access (
    principal oid NOT NULL,
    holder text NOT NULL,
    PRIMARY KEY (principal, holder)
);

CREATE FUNCTION psyche_ingest.allowed(actor name, wanted text) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT FROM psyche_ingest.access a JOIN pg_roles r ON r.oid = a.principal
                   WHERE a.holder = wanted AND pg_has_role(actor, r.oid, 'USAGE'))
$$;

-- These bind every login but the owner, whose queries name the person. A backup
-- by the owner therefore reads everything. Each policy sees the table above it
-- through that table's own policy.
ALTER TABLE psyche_ingest.accounts ENABLE ROW LEVEL SECURITY;
CREATE POLICY one_holder ON psyche_ingest.accounts
    USING (psyche_ingest.allowed(CURRENT_USER, holder));
ALTER TABLE psyche_ingest.rooms ENABLE ROW LEVEL SECURITY;
CREATE POLICY one_holder ON psyche_ingest.rooms
    USING (EXISTS (SELECT FROM psyche_ingest.accounts a WHERE a.id = rooms.account));
ALTER TABLE psyche_ingest.messages ENABLE ROW LEVEL SECURITY;
CREATE POLICY one_holder ON psyche_ingest.messages
    USING (EXISTS (SELECT FROM psyche_ingest.rooms r WHERE r.id = messages.room));
ALTER TABLE psyche_ingest.versions ENABLE ROW LEVEL SECURITY;
CREATE POLICY one_holder ON psyche_ingest.versions
    USING (EXISTS (SELECT FROM psyche_ingest.messages m WHERE m.id = versions.message));
ALTER TABLE psyche_ingest.attachments ENABLE ROW LEVEL SECURITY;
CREATE POLICY one_holder ON psyche_ingest.attachments
    USING (EXISTS (SELECT FROM psyche_ingest.messages m WHERE m.id = attachments.message));
ALTER TABLE psyche_ingest.access ENABLE ROW LEVEL SECURITY;
