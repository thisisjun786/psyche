-- Owner-only disposable data. A new build gets a new id even if a crashed
-- attempt used the same generation number. No writer can upsert a retired id.
CREATE SCHEMA IF NOT EXISTS psyche_links;
REVOKE ALL ON SCHEMA psyche_links FROM PUBLIC;
CREATE TABLE IF NOT EXISTS psyche_links.generations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    agent_id text NOT NULL,
    holder text NOT NULL,
    epoch uuid NOT NULL,
    generation bigint NOT NULL,
    seq bigint NOT NULL,
    UNIQUE (agent_id, holder, epoch, generation)
);
CREATE TABLE IF NOT EXISTS psyche_links.edges (
    build uuid NOT NULL REFERENCES psyche_links.generations ON DELETE CASCADE,
    dep_id uuid NOT NULL,
    input_kind text NOT NULL,
    input_id uuid NOT NULL,
    consumer_kind text NOT NULL,
    consumer_id uuid NOT NULL,
    field text NOT NULL,
    PRIMARY KEY (build, dep_id)
);
CREATE INDEX IF NOT EXISTS edges_by_input ON psyche_links.edges (build, input_kind, input_id);
REVOKE ALL ON psyche_links.generations, psyche_links.edges FROM PUBLIC;
