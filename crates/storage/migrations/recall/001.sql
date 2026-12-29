-- SPDX-License-Identifier: AGPL-3.0-only
CREATE SCHEMA psyche_recall;

CREATE TABLE psyche_recall.config (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    dims integer UNIQUE NOT NULL CHECK (dims BETWEEN 1 AND 16000)
);
CREATE TABLE psyche_recall.marks (
    owner text PRIMARY KEY,
    record bigint NOT NULL DEFAULT 0,
    withdrawal bigint NOT NULL DEFAULT 0
);
CREATE TABLE psyche_recall.falls (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    ref jsonb,
    PRIMARY KEY (owner, ref)
);
CREATE TABLE psyche_recall.docs (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    ref jsonb,
    seq bigint,
    body jsonb NOT NULL,
    known bigint NOT NULL,
    starts bigint,
    ends bigint,
    uttered bigint,
    names text[] NOT NULL,
    evidence jsonb[] NOT NULL,
    parents jsonb[] NOT NULL,
    replaces jsonb,
    subject text,
    object text,
    fallen boolean NOT NULL DEFAULT false,
    replaced_by bigint,
    replaced_at bigint,
    closed_at bigint,
    undecided bigint[] NOT NULL DEFAULT '{}',
    repeats bigint[] NOT NULL DEFAULT '{}',
    words tsvector NOT NULL,
    embedding @vector@.vector,
    dims integer GENERATED ALWAYS AS (@vector@.vector_dims(embedding)) STORED REFERENCES psyche_recall.config(dims),
    PRIMARY KEY (owner, ref),
    UNIQUE (owner, seq)
) WITH (toast_tuple_target=4096);
CREATE INDEX ON psyche_recall.docs (owner, (body->>'session'), ((body->>'place')::numeric)) WHERE seq IS NULL;
CREATE INDEX ON psyche_recall.docs (owner, replaces) WHERE replaces IS NOT NULL;
CREATE INDEX ON psyche_recall.docs (owner) WHERE body->>'fiction'='true';
CREATE INDEX ON psyche_recall.docs USING gin (parents) WHERE cardinality(parents)>0;
CREATE INDEX ON psyche_recall.docs USING gin (names) WHERE NOT fallen;
CREATE INDEX ON psyche_recall.docs USING gin (evidence) WHERE NOT fallen;
CREATE INDEX ON psyche_recall.docs USING gin (words) WHERE NOT fallen;
