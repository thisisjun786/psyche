-- SPDX-License-Identifier: AGPL-3.0-only
-- What is collected to teach models later, apart from the operating ledger.
-- Seven tables. An original stays where it is and `refs` holds its address, so
-- nothing here has a foreign key to another schema. An original that is deleted
-- leaves its address behind, and an export finds nothing at it.
-- Rows are only added. Nothing expires and nothing is deleted in cascade.

-- Whose work it is.
CREATE TABLE psyche_corpus.scopes (
    id bytea PRIMARY KEY CHECK (octet_length(id) = 32),
    product text NOT NULL,
    person text NOT NULL,
    agent text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (product, person, agent)
);

-- Long text that is stored nowhere else, such as the prompt of a judgment. One
-- row for the same text, however often it is used.
CREATE TABLE psyche_corpus.blobs (
    sha256 bytea PRIMARY KEY CHECK (octet_length(sha256) = 32),
    content bytea NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now()
);

-- One conversation, delegated task or engine step from its start to its end.
CREATE TABLE psyche_corpus.episodes (
    id text PRIMARY KEY CHECK (id <> ''),
    scope bytea NOT NULL REFERENCES psyche_corpus.scopes,
    module text NOT NULL,
    kind text NOT NULL,
    -- Who caused it, and how many times a model learned from a model before it.
    origin text NOT NULL,
    generation integer NOT NULL DEFAULT 0 CHECK (generation >= 0),
    -- The episode that this one runs again.
    replay_of text CHECK (replay_of <> ''),
    -- The episode at the top of the lineage, which can be this one.
    root text NOT NULL CHECK (root <> ''),
    -- The goal or job it belongs to.
    job text CHECK (job <> ''),
    started_at timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    CHECK (origin <> 'replay' OR replay_of IS NOT NULL)
);
CREATE INDEX by_scope ON psyche_corpus.episodes (scope, started_at);
CREATE INDEX by_root ON psyche_corpus.episodes (root);

-- What happened in an episode: a model call, a tool, a retry, a compaction, a
-- stage, a screen, a judgment, or a decision of an engine, also to do nothing.
CREATE TABLE psyche_corpus.steps (
    -- The hash of the next three, which name a step for good.
    id bytea PRIMARY KEY CHECK (octet_length(id) = 32),
    -- Where it was read and its number there. A reader goes on after the last.
    stream text NOT NULL CHECK (stream <> ''),
    position bigint NOT NULL CHECK (position >= 0),
    revision bigint NOT NULL,
    episode text NOT NULL REFERENCES psyche_corpus.episodes,
    module text NOT NULL,
    kind text NOT NULL,
    turn bigint,
    -- The provider or connection, and the model that really answered.
    route text CHECK (btrim(route) <> ''),
    model text CHECK (btrim(model) <> ''),
    outcome text NOT NULL,
    body jsonb NOT NULL,
    -- The hash of everything that was said about this step.
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    at timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (stream, position, revision),
    CONSTRAINT calls_name_route_and_model
        CHECK (kind NOT IN ('model', 'judgment') OR (route IS NOT NULL AND model IS NOT NULL))
);
CREATE INDEX by_episode ON psyche_corpus.steps (episode, at, position);

-- What a step read or wrote: the address of an original in its own store, or a
-- text in `blobs`.
CREATE TABLE psyche_corpus.refs (
    step bytea NOT NULL REFERENCES psyche_corpus.steps,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    role text NOT NULL,
    store text NOT NULL,
    address text NOT NULL CHECK (address <> ''),
    revision bigint NOT NULL,
    blob bytea REFERENCES psyche_corpus.blobs,
    PRIMARY KEY (step, ordinal),
    CHECK ((store = 'blob') = (blob IS NOT NULL))
);
CREATE INDEX by_address ON psyche_corpus.refs (address);
CREATE INDEX by_blob ON psyche_corpus.refs (blob) WHERE blob IS NOT NULL;

-- How people took it. The newest revision of an ID counts. It can arrive before
-- its episode, so it points to one without a foreign key.
CREATE TABLE psyche_corpus.signals (
    id text NOT NULL CHECK (id <> ''),
    revision bigint NOT NULL,
    episode text NOT NULL CHECK (episode <> ''),
    -- The step it is about. NULL means the whole episode.
    step bytea CHECK (octet_length(step) = 32),
    kind text NOT NULL,
    -- Only a rating that a person gave on purpose has these two.
    good boolean,
    reason text,
    at timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (id, revision),
    CHECK ((kind = 'feedback') = (good IS NOT NULL)),
    CHECK (kind = 'feedback' OR reason IS NULL)
);
CREATE INDEX signals_by_episode ON psyche_corpus.signals (episode);

-- What was taken out for training, and by which rules. The examples themselves
-- are not stored again.
CREATE TABLE psyche_corpus.datasets (
    name text NOT NULL CHECK (name <> ''),
    version integer NOT NULL CHECK (version > 0),
    criteria jsonb NOT NULL,
    episodes bigint NOT NULL,
    steps bigint NOT NULL,
    left_out jsonb NOT NULL,
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    frozen_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (name, version)
);

-- A running agent never reads this. The owner of the tables is free of row
-- security, which a backup and an export need. Anybody else can at most add
-- rows, and only if the owner grants that. No policy lets them see one.
REVOKE ALL ON SCHEMA psyche_corpus FROM PUBLIC;
ALTER TABLE psyche_corpus.scopes ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_corpus.blobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_corpus.episodes ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_corpus.steps ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_corpus.refs ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_corpus.signals ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_corpus.datasets ENABLE ROW LEVEL SECURITY;
CREATE POLICY add_only ON psyche_corpus.scopes FOR INSERT WITH CHECK (true);
CREATE POLICY add_only ON psyche_corpus.blobs FOR INSERT WITH CHECK (true);
CREATE POLICY add_only ON psyche_corpus.episodes FOR INSERT WITH CHECK (true);
CREATE POLICY add_only ON psyche_corpus.steps FOR INSERT WITH CHECK (true);
CREATE POLICY add_only ON psyche_corpus.refs FOR INSERT WITH CHECK (true);
CREATE POLICY add_only ON psyche_corpus.signals FOR INSERT WITH CHECK (true);

-- Where a writer that may not read goes on. It tells two numbers and no content.
CREATE FUNCTION psyche_corpus.reached(stream text, OUT furthest bigint, OUT latest timestamptz)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT max(s.position), max(s.recorded_at)
    FROM psyche_corpus.steps s WHERE s.stream = reached.stream
$$;
REVOKE ALL ON FUNCTION psyche_corpus.reached(text) FROM PUBLIC;

-- How many of these steps are here with other contents. It tells a count.
CREATE FUNCTION psyche_corpus.differing(ids bytea[], prints bytea[]) RETURNS bigint
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT count(*) FROM unnest(ids, prints) AS sent(id, print)
    JOIN psyche_corpus.steps s ON s.id = sent.id AND s.fingerprint <> sent.print
$$;
REVOKE ALL ON FUNCTION psyche_corpus.differing(bytea[], bytea[]) FROM PUBLIC;
