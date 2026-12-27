-- SPDX-License-Identifier: MIT
WITH centers AS (
    SELECT ref,body->>'session' AS session FROM psyche_recall.docs
    WHERE owner=$1 AND ref NOT IN (SELECT psyche_recall.restricted($1,false)) AND ref=ANY($2::jsonb[]) AND seq IS NULL AND NOT fallen
), ordered AS (
    SELECT ref,body,body->>'session' AS session,
        row_number() OVER (PARTITION BY body->>'session'
            ORDER BY (body->>'place')::numeric, ref->>'id' COLLATE "C",ref->'revision') AS pos
    FROM psyche_recall.docs
    WHERE owner=$1 AND ref NOT IN (SELECT psyche_recall.restricted($1,false)) AND seq IS NULL AND NOT fallen
      AND body->>'session' IN (SELECT session FROM centers)
)
SELECT l.body FROM ordered l WHERE EXISTS (
    SELECT FROM ordered c WHERE c.session=l.session AND c.ref=ANY($2) AND abs(l.pos-c.pos)<=$3
) ORDER BY l.session COLLATE "C",l.pos
