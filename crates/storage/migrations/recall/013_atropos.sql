-- SPDX-License-Identifier: AGPL-3.0-only
-- The recall view takes the name of its engine. Views, indexes, constraints and
-- triggers follow the rename. PostgreSQL keeps function bodies and setting names
-- as text, so they are written again. Installations before this one keep every row.
ALTER SCHEMA psyche_recall RENAME TO psyche_atropos;

CREATE OR REPLACE FUNCTION psyche_atropos.project(d psyche_atropos.docs) RETURNS void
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
        INSERT INTO psyche_atropos.live_vectors VALUES (d.owner,d.ref,d.seq,d.embedding,d.known);
    END IF;
    INSERT INTO psyche_atropos.live_times VALUES (d.owner,d.ref,d.seq,first_ms,last_ms);
    IF cardinality(d.names)>0 THEN
        INSERT INTO psyche_atropos.live_names
        SELECT d.owner,n,d.seq,CASE n WHEN d.subject THEN d.object WHEN d.object THEN d.subject END
        FROM unnest(d.names) n;
    END IF;
END $$;

CREATE OR REPLACE FUNCTION psyche_atropos.sync_doc() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    IF TG_OP='INSERT' THEN
        IF cardinality(NEW.evidence)>0 OR cardinality(NEW.parents)>0 THEN
            INSERT INTO psyche_atropos.dependencies
            SELECT NEW.owner,unnest(NEW.evidence),NEW.ref,false
            UNION SELECT NEW.owner,unnest(NEW.parents),NEW.ref,true;
        END IF;
    ELSE
        IF (OLD.fallen OR OLD.replaced_by IS NOT NULL) =
           (NEW.fallen OR NEW.replaced_by IS NOT NULL) THEN RETURN NULL; END IF;
        DELETE FROM psyche_atropos.live_vectors WHERE owner=NEW.owner AND ref=NEW.ref;
        DELETE FROM psyche_atropos.live_times WHERE owner=NEW.owner AND ref=NEW.ref;
        DELETE FROM psyche_atropos.live_names WHERE owner=NEW.owner AND seq=NEW.seq;
    END IF;
    PERFORM psyche_atropos.project(NEW);
    RETURN NULL;
END $$;

CREATE OR REPLACE FUNCTION psyche_atropos.erase_verdicts(who text, touched jsonb[]) RETURNS void
LANGUAGE sql SET search_path=pg_catalog AS $$
    WITH removed AS (
        DELETE FROM psyche_atropos.verdicts v
        WHERE (who IS NULL OR (v.owner=who AND
              (v.ref=ANY(touched) OR v.earlier=ANY(touched) OR v.later=ANY(touched))))
          AND EXISTS (SELECT FROM psyche_atropos.falls f
                      WHERE f.owner=v.owner AND f.ref IN (v.ref,v.earlier,v.later))
        RETURNING owner,ref
    )
    INSERT INTO psyche_atropos.falls SELECT owner,ref FROM removed ON CONFLICT DO NOTHING
$$;

CREATE OR REPLACE FUNCTION psyche_atropos.restricted(account text, sharing boolean)
RETURNS SETOF jsonb LANGUAGE sql STABLE PARALLEL SAFE SET search_path=pg_catalog AS $$
    WITH RECURSIVE blocked(ref) AS (
        SELECT ref FROM psyche_atropos.docs
        WHERE owner=account AND NOT fallen
          AND (body->>'visibility'='private' OR body->>'kind'='reading')
          AND (sharing OR body->>'holder' IS DISTINCT FROM account::jsonb->>2)
        UNION
        SELECT d.child FROM blocked b JOIN psyche_atropos.dependencies d
            ON d.owner=account AND d.source=b.ref AND d.required
    )
    SELECT ref FROM blocked
    UNION SELECT unnest(d.evidence) FROM blocked b JOIN psyche_atropos.docs d
        ON d.owner=account AND d.ref=b.ref
$$;

CREATE OR REPLACE FUNCTION psyche_atropos.peer_lost(who text, sources jsonb[]) RETURNS boolean
LANGUAGE sql STABLE SET search_path=pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM unnest(sources) s
        WHERE EXISTS (SELECT FROM psyche_atropos.falls f
                      WHERE f.owner=who AND f.ref->>'id'=s->>'id')
           OR EXISTS (SELECT FROM psyche_atropos.falls f
                      WHERE f.owner=who AND f.ref=jsonb_build_object('retired',s))
    )
$$;

ALTER POLICY peer_observer ON psyche_atropos.peer_entries USING (
    owner = nullif(current_setting('psyche_atropos.owner',true),'')
    AND observer = nullif(current_setting('psyche_atropos.observer',true),'')
);
