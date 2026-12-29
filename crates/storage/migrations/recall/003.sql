-- SPDX-License-Identifier: AGPL-3.0-only
CREATE TABLE psyche_recall.live_vectors (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    ref jsonb,
    seq bigint,
    embedding @vector@.vector NOT NULL,
    PRIMARY KEY(owner,ref)
) PARTITION BY HASH(owner);
DO $$
BEGIN
    FOR i IN 0..15 LOOP
        EXECUTE format('CREATE TABLE psyche_recall.vectors_%s PARTITION OF psyche_recall.live_vectors
                        FOR VALUES WITH (modulus 16, remainder %s)
                        WITH (parallel_workers=6)',i,i);
    END LOOP;
END $$;

CREATE TABLE psyche_recall.live_times (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    ref jsonb,
    seq bigint,
    lo bigint NOT NULL,
    hi bigint NOT NULL,
    PRIMARY KEY(owner,ref)
);
CREATE INDEX ON psyche_recall.live_times(owner,lo,seq,ref);
CREATE INDEX ON psyche_recall.live_times(owner,hi DESC,seq,ref);
CREATE INDEX ON psyche_recall.live_times USING gist(numrange(lo,hi,'[]'));

CREATE TABLE psyche_recall.live_names (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    name text,
    seq bigint,
    neighbor text,
    PRIMARY KEY(owner,name,seq) INCLUDE(neighbor)
);
CREATE INDEX ON psyche_recall.live_names(owner,seq);

CREATE TABLE psyche_recall.dependencies (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    source jsonb,
    child jsonb,
    required boolean,
    PRIMARY KEY(owner,source,required,child)
);
CREATE INDEX ON psyche_recall.verdicts(owner,earlier);
CREATE INDEX ON psyche_recall.verdicts(owner,later);

CREATE OR REPLACE VIEW psyche_recall.edges AS
WITH decisions AS (
    SELECT owner,earlier,later,coalesce(standing->>'replaces',standing#>>'{}') AS kind,boundary,ref,learned_at
    FROM psyche_recall.verdicts v WHERE NOT EXISTS(
        SELECT FROM psyche_recall.falls f WHERE f.owner=v.owner AND f.ref=v.ref)
    UNION ALL
    SELECT owner,replaces,ref,body#>>'{replaces,why}',starts,NULL,known
    FROM psyche_recall.docs WHERE replaces IS NOT NULL AND body->>'kind' IN ('reading','page')
)
SELECT v.owner,a.seq AS earlier,b.seq AS later,greatest(a.known,b.known,v.learned_at) AS known,
       v.kind,v.boundary,v.ref,v.earlier AS old_ref,v.later AS new_ref
FROM decisions v
JOIN psyche_recall.docs a ON a.owner=v.owner AND a.ref=v.earlier
JOIN psyche_recall.docs b ON b.owner=v.owner AND b.ref=v.later
WHERE NOT a.fallen AND NOT b.fallen AND a.body->'fiction'=b.body->'fiction'
  AND a.seq<>b.seq AND (v.ref IS NOT NULL OR
      (a.body->'kind'=b.body->'kind' AND a.body->'holder'=b.body->'holder'));

CREATE FUNCTION psyche_recall.project(d psyche_recall.docs) RETURNS void
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE
    first_ms bigint := coalesce(d.starts,'-9223372036854775808'::bigint);
    last_ms bigint := 9223372036854775807;
BEGIN
    IF d.fallen OR d.replaced_by IS NOT NULL THEN RETURN; END IF;
    IF d.starts IS NULL AND d.ends IS NULL THEN
        first_ms := coalesce(d.uttered,d.known);
        last_ms := first_ms;
    ELSIF d.ends IS NOT NULL THEN
        IF d.ends<=first_ms THEN RETURN; END IF;
        last_ms := d.ends-1;
    END IF;
    IF d.embedding IS NOT NULL THEN
        INSERT INTO psyche_recall.live_vectors VALUES (d.owner,d.ref,d.seq,d.embedding);
    END IF;
    INSERT INTO psyche_recall.live_times VALUES (d.owner,d.ref,d.seq,first_ms,last_ms);
    IF cardinality(d.names)>0 THEN
        INSERT INTO psyche_recall.live_names
        SELECT d.owner,n,d.seq,CASE n WHEN d.subject THEN d.object WHEN d.object THEN d.subject END
        FROM unnest(d.names) n;
    END IF;
END $$;

CREATE FUNCTION psyche_recall.sync_doc() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    IF TG_OP='INSERT' THEN
        IF cardinality(NEW.evidence)>0 OR cardinality(NEW.parents)>0 THEN
            INSERT INTO psyche_recall.dependencies
            SELECT NEW.owner,unnest(NEW.evidence),NEW.ref,false
            UNION SELECT NEW.owner,unnest(NEW.parents),NEW.ref,true;
        END IF;
    ELSE
        IF (OLD.fallen OR OLD.replaced_by IS NOT NULL) =
           (NEW.fallen OR NEW.replaced_by IS NOT NULL) THEN RETURN NULL; END IF;
        DELETE FROM psyche_recall.live_vectors WHERE owner=NEW.owner AND ref=NEW.ref;
        DELETE FROM psyche_recall.live_times WHERE owner=NEW.owner AND ref=NEW.ref;
        DELETE FROM psyche_recall.live_names WHERE owner=NEW.owner AND seq=NEW.seq;
    END IF;
    PERFORM psyche_recall.project(NEW);
    RETURN NULL;
END $$;
CREATE TRIGGER sync_doc AFTER INSERT OR UPDATE OF fallen,replaced_by ON psyche_recall.docs
FOR EACH ROW EXECUTE FUNCTION psyche_recall.sync_doc();

INSERT INTO psyche_recall.dependencies SELECT owner,unnest(evidence),ref,false FROM psyche_recall.docs
    UNION ALL SELECT owner,unnest(parents),ref,true FROM psyche_recall.docs ON CONFLICT DO NOTHING;
DO $$ BEGIN
    PERFORM psyche_recall.project(d) FROM psyche_recall.docs d WHERE NOT fallen AND replaced_by IS NULL ORDER BY owner,seq;
END $$;
