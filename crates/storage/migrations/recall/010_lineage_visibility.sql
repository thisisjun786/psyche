-- SPDX-License-Identifier: AGPL-3.0-only
-- Keep metadata on the immutable claim. Missing keys are legacy, untagged
-- statements. A reading still belongs to its holder even without visibility.
ALTER TABLE psyche_recall.docs ADD CONSTRAINT lineage_metadata CHECK (
    (body->>'confidence' IS NULL OR body->>'confidence' IN ('low','medium','high'))
    AND (body->>'visibility' IS NULL OR body->>'visibility' IN ('shared','private'))
    AND (body->>'revision_state' IS NULL OR body->>'revision_state' IN ('edited','approved'))
) NOT VALID;
CREATE INDEX restricted_claims ON psyche_recall.docs(owner,ref)
    WHERE NOT fallen AND (body->>'visibility'='private' OR body->>'kind'='reading');

-- Exclude before scoring, counting, or traversing a link. A required parent
-- restricts all its descendants. A raw quote of a hidden claim cannot be
-- returned as a standalone search hit or as a neighbouring line of context.
CREATE FUNCTION psyche_recall.restricted(account text, sharing boolean)
RETURNS SETOF jsonb LANGUAGE sql STABLE PARALLEL SAFE SET search_path=pg_catalog AS $$
    WITH RECURSIVE blocked(ref) AS (
        SELECT ref FROM psyche_recall.docs
        WHERE owner=account AND NOT fallen
          AND (body->>'visibility'='private' OR body->>'kind'='reading')
          AND (sharing OR body->>'holder' IS DISTINCT FROM account::jsonb->>2)
        UNION
        SELECT d.child FROM blocked b JOIN psyche_recall.dependencies d
            ON d.owner=account AND d.source=b.ref AND d.required
    )
    SELECT ref FROM blocked
    UNION SELECT unnest(d.evidence) FROM blocked b JOIN psyche_recall.docs d
        ON d.owner=account AND d.ref=b.ref
$$;

CREATE OR REPLACE VIEW psyche_recall.relations AS
SELECT owner,ref,seq,known,starts,ends,replaced_at,
       body->>'kind' AS kind,body->>'holder' COLLATE "C" AS holder,
       (body#>>'{relation,subject}') COLLATE "C" AS subj,
       (body#>>'{relation,predicate}') COLLATE "C" AS pred,
       (body#>>'{relation,object}') COLLATE "C" AS obj,
       coalesce((body->>'fiction')::boolean,false) AS fiction
FROM psyche_recall.docs WHERE NOT fallen AND subject IS NOT NULL AND object IS NOT NULL
    AND body->>'visibility' IS DISTINCT FROM 'private';
