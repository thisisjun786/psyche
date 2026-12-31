-- SPDX-License-Identifier: AGPL-3.0-only
WITH blocked AS MATERIALIZED (
    SELECT psyche_atropos.restricted($1,false) AS ref
), requested AS (
    SELECT ref,body,
        CASE WHEN ref IN (SELECT ref FROM blocked) THEN (
            SELECT coalesce(jsonb_agg(q),'[]'::jsonb)
            FROM psyche_atropos.dependencies dep
            JOIN psyche_atropos.docs c ON c.owner=$1 AND c.ref=dep.child AND NOT c.fallen
            CROSS JOIN LATERAL jsonb_array_elements(c.body->'evidence') q
            WHERE dep.owner=$1 AND dep.source=l.ref AND NOT dep.required
              AND dep.child NOT IN (SELECT ref FROM blocked) AND q->'line'=l.ref
              -- A whole-line paraphrase cannot unmask a restricted source.
              AND ((q->>'start')::bigint <> 0
                OR (q->>'end')::bigint <> octet_length(l.body->>'text')
                OR c.body->>'text'=l.body->>'text')
        ) END AS quotes
    FROM psyche_atropos.docs l
    WHERE owner=$1 AND ref=ANY($2::jsonb[]) AND seq IS NULL AND NOT fallen
), centers AS (
    SELECT * FROM requested WHERE quotes IS DISTINCT FROM '[]'::jsonb
), context AS (
    SELECT * FROM centers
    UNION ALL
    SELECT ref,body,NULL FROM psyche_atropos.docs
    WHERE $3::bigint>0 AND owner=$1 AND seq IS NULL AND NOT fallen
      AND ref<>ALL($2) AND ref NOT IN (SELECT ref FROM blocked)
      AND body->>'session' IN (SELECT body->>'session' FROM centers)
), ordered AS (
    SELECT ref,body,quotes,body->>'session' AS session,
        row_number() OVER (PARTITION BY body->>'session'
            ORDER BY (body->>'place')::numeric, ref->>'id' COLLATE "C",ref->'revision') AS pos
    FROM context
)
SELECT l.body,l.quotes FROM ordered l WHERE $3=0 OR EXISTS (
    SELECT FROM ordered c WHERE c.session=l.session AND c.ref=ANY($2) AND abs(l.pos-c.pos)<=$3
) ORDER BY l.session COLLATE "C",l.pos
