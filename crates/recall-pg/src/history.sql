-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE family(seq) AS (
    SELECT seq FROM psyche_atropos.docs
    WHERE owner=$1 AND seq=ANY($2::bigint[]) AND NOT fallen
      AND ($4::bigint IS NULL OR known<=$4)
      AND (NOT $5::boolean OR ref NOT IN (SELECT psyche_atropos.restricted($1,false)))
    UNION
    SELECT CASE WHEN f.seq=e.earlier THEN e.later ELSE e.earlier END FROM family f
    JOIN psyche_atropos.edges e ON e.owner=$1 AND f.seq IN (e.earlier,e.later)
      AND e.kind IN ('changed','ended','corrected','reread')
    WHERE $3::boolean
)
SELECT d.seq, d.body || jsonb_build_object(
    'replaces',CASE WHEN EXISTS(SELECT FROM psyche_atropos.docs p WHERE p.owner=$1
        AND p.ref=d.replaces AND NOT p.fallen AND p.body->'fiction'=d.body->'fiction'
        AND ($4 IS NULL OR p.known<=$4)
        AND p.seq<>d.seq AND d.body->>'kind' IN ('reading','page')
        AND p.body->'kind'=d.body->'kind' AND p.body->'holder'=d.body->'holder')
        THEN d.body->'replaces' END,
    'evidence',ARRAY(SELECT q FROM jsonb_array_elements(d.body->'evidence') q
        WHERE NOT EXISTS(SELECT FROM psyche_atropos.falls x WHERE x.owner=$1 AND x.ref=q->'line'))
),CASE WHEN $4 IS NULL THEN d.replaced_by ELSE past.successor END,
CASE WHEN $4 IS NULL THEN d.undecided ELSE coalesce(past.disputed,'{}') END,
CASE WHEN $4 IS NULL THEN d.repeats ELSE coalesce(past.same,'{}') END,
CASE WHEN $3 THEN ARRAY(
    SELECT e.later FROM psyche_atropos.edges e WHERE e.owner=$1 AND e.old_ref=d.ref
      AND e.kind IN ('changed','ended','corrected','reread')
) END
FROM family f JOIN psyche_atropos.docs d ON d.owner=$1 AND d.seq=f.seq
-- A cutoff can remove standing edges but cannot introduce a new one.
LEFT JOIN LATERAL (
    SELECT min(peer) FILTER (WHERE kind IN ('changed','ended','corrected','reread')) AS successor,
        array_agg(DISTINCT peer ORDER BY peer) FILTER (WHERE kind='undecided') AS disputed,
        array_agg(DISTINCT peer ORDER BY peer) FILTER (WHERE kind='repeats') AS same
    FROM (
        SELECT later AS peer,kind FROM psyche_atropos.edges
        WHERE owner=$1 AND old_ref=d.ref AND known<=$4
        UNION ALL
        SELECT earlier,kind FROM psyche_atropos.edges
        WHERE owner=$1 AND new_ref=d.ref AND known<=$4 AND kind IN ('undecided','repeats')
    ) incident
    WHERE $4 IS NOT NULL AND (d.replaced_at<=$4 OR cardinality(d.undecided)>0 OR cardinality(d.repeats)>0)
) past ON true
ORDER BY CASE WHEN NOT $3 THEN array_position($2,d.seq) END
