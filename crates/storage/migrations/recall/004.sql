-- SPDX-License-Identifier: AGPL-3.0-only
ALTER TABLE psyche_recall.live_vectors ADD COLUMN known bigint;
UPDATE psyche_recall.live_vectors v SET known=d.known
FROM psyche_recall.docs d WHERE d.owner=v.owner AND d.ref=v.ref;
ALTER TABLE psyche_recall.live_vectors ALTER COLUMN known SET NOT NULL;
CREATE INDEX ON psyche_recall.docs(owner,replaced_at)
    WHERE NOT fallen AND replaced_at IS NOT NULL AND embedding IS NOT NULL;

CREATE OR REPLACE FUNCTION psyche_recall.project(d psyche_recall.docs) RETURNS void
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
        INSERT INTO psyche_recall.live_vectors VALUES (d.owner,d.ref,d.seq,d.embedding,d.known);
    END IF;
    INSERT INTO psyche_recall.live_times VALUES (d.owner,d.ref,d.seq,first_ms,last_ms);
    IF cardinality(d.names)>0 THEN
        INSERT INTO psyche_recall.live_names
        SELECT d.owner,n,d.seq,CASE n WHEN d.subject THEN d.object WHEN d.object THEN d.subject END
        FROM unnest(d.names) n;
    END IF;
END $$;
