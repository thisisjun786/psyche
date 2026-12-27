-- SPDX-License-Identifier: MIT
WITH RECURSIVE family(seq) AS (
    SELECT seq FROM psyche_recall.docs
    WHERE owner=$1 AND seq=ANY($2::bigint[]) AND NOT fallen
    UNION
    SELECT CASE WHEN f.seq=e.earlier THEN e.later ELSE e.earlier END FROM family f
    JOIN psyche_recall.edges e ON e.owner=$1 AND f.seq IN (e.earlier,e.later)
      AND e.kind IN ('changed','ended','corrected','reread')
    WHERE $3::boolean
)
SELECT d.seq, d.body || jsonb_build_object(
    'replaces',CASE WHEN EXISTS(SELECT FROM psyche_recall.docs p WHERE p.owner=$1
        AND p.ref=d.replaces AND NOT p.fallen AND p.body->'fiction'=d.body->'fiction'
        AND p.seq<>d.seq AND d.body->>'kind' IN ('reading','page')
        AND p.body->'kind'=d.body->'kind' AND p.body->'holder'=d.body->'holder')
        THEN d.body->'replaces' END,
    'evidence',ARRAY(SELECT q FROM jsonb_array_elements(d.body->'evidence') q
        WHERE NOT EXISTS(SELECT FROM psyche_recall.falls x WHERE x.owner=$1 AND x.ref=q->'line'))
),d.replaced_by,d.undecided,d.repeats,
CASE WHEN $3 THEN ARRAY(
    SELECT e.later FROM psyche_recall.edges e WHERE e.owner=$1 AND e.old_ref=d.ref
      AND e.kind IN ('changed','ended','corrected','reread')
) END
FROM family f JOIN psyche_recall.docs d ON d.owner=$1 AND d.seq=f.seq
ORDER BY CASE WHEN NOT $3 THEN array_position($2,d.seq) END
