-- SPDX-License-Identifier: AGPL-3.0-only
-- A conservative hint under the mark lock. Owners without peer records
-- need no extra statements when processing withdrawals or journal edits.
ALTER TABLE psyche_recall.marks ADD COLUMN has_peers boolean NOT NULL DEFAULT false;

CREATE TABLE psyche_recall.peer_entries (
    owner text REFERENCES psyche_recall.marks,
    seq bigint CHECK (seq > 0),
    observer text NOT NULL CHECK ((owner::jsonb->>2 = observer) IS TRUE),
    target text NOT NULL CHECK (target IN (observer,owner::jsonb->>1)),
    kind text NOT NULL CHECK (kind IN ('trait','taste','feeling','relationship')),
    topic text NOT NULL,
    text text NOT NULL,
    confidence text NOT NULL CHECK (confidence IN ('low','medium','high')),
    learned_at bigint NOT NULL,
    evidence jsonb NOT NULL CHECK (jsonb_array_length(evidence) BETWEEN 2 AND 32),
    sources jsonb[] NOT NULL CHECK (cardinality(sources) > 0),
    PRIMARY KEY (owner,seq)
);
CREATE INDEX peer_pair ON psyche_recall.peer_entries(owner,observer,target,seq);

ALTER TABLE psyche_recall.peer_entries ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_recall.peer_entries FORCE ROW LEVEL SECURITY;
-- The same predicate checks incoming rows. An unset or reset setting
-- never matches, including on a pooled connection after commit.
CREATE POLICY peer_observer ON psyche_recall.peer_entries USING (
    owner = nullif(current_setting('psyche_recall.owner',true),'')
    AND observer = nullif(current_setting('psyche_recall.observer',true),'')
);

-- Plain losses cover the entire ID. Exact retirements preserve other revisions.
CREATE FUNCTION psyche_recall.peer_lost(who text, sources jsonb[]) RETURNS boolean
LANGUAGE sql STABLE SET search_path=pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM unnest(sources) s
        WHERE EXISTS (SELECT FROM psyche_recall.falls f
                      WHERE f.owner=who AND f.ref->>'id'=s->>'id')
           OR EXISTS (SELECT FROM psyche_recall.falls f
                      WHERE f.owner=who AND f.ref=jsonb_build_object('retired',s))
    )
$$;
