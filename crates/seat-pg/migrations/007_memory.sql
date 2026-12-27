-- SPDX-License-Identifier: MIT
-- A single durable row owns the original. Eviction removes membership in
-- the partial working index, without making another copy of the words.
CREATE TABLE psyche_seat.memories (
    seat bigint NOT NULL REFERENCES psyche_seat.seats,
    owner text NOT NULL CHECK (owner <> ''),
    project text NOT NULL CHECK (project <> ''),
    source text NOT NULL CHECK (source <> ''),
    revision bigint NOT NULL,
    private boolean NOT NULL,
    working boolean NOT NULL,
    payload jsonb,
    PRIMARY KEY (seat,owner,project,source,revision),
    CHECK (payload IS NOT NULL OR NOT working)
);
CREATE INDEX working_memories ON psyche_seat.memories(seat,owner,project) WHERE working;
CREATE INDEX memory_source ON psyche_seat.memories(seat,source) WHERE payload IS NOT NULL;
ALTER TABLE psyche_seat.memories ALTER COLUMN payload SET STATISTICS 0;
ALTER TABLE psyche_seat.memories ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_seat.memories FORCE ROW LEVEL SECURITY;
CREATE POLICY memory_scope ON psyche_seat.memories USING (
    seat::text = current_setting('psyche_memory.seat',true)
    AND owner = current_setting('psyche_memory.owner',true)
    AND project = current_setting('psyche_memory.project',true)
    AND (NOT private OR current_setting('psyche_memory.private',true)='yes')
    AND payload IS NOT NULL
);

-- Only the installation owner's withdrawal trigger may span projects.
CREATE POLICY memory_scrub ON psyche_seat.memories USING (
    pg_trigger_depth() > 0 AND current_setting('psyche_memory.scrub',true)='yes'
    AND current_user = (SELECT pg_get_userbyid(relowner) FROM pg_class
                        WHERE oid='psyche_seat.memories'::regclass)
) WITH CHECK (payload IS NULL AND NOT working);

CREATE FUNCTION psyche_seat.erase_memory() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog
SET psyche_memory.scrub = 'yes' AS $$
BEGIN
    UPDATE psyche_seat.memories SET payload=NULL, working=false
    WHERE seat=NEW.seat AND source=NEW.id AND payload IS NOT NULL;
    RETURN NULL;
END
$$;
CREATE TRIGGER erase_memory AFTER UPDATE OF fallen ON psyche_seat.sources
FOR EACH ROW WHEN (OLD.fallen IS NULL AND NEW.fallen IS NOT NULL)
EXECUTE FUNCTION psyche_seat.erase_memory();
