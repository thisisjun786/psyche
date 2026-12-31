-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE active AS NOT MATERIALIZED (
    SELECT subj,obj,kind FROM psyche_atropos.relations
    WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,true)) AND fiction=$8 AND known<=$2 AND (replaced_at IS NULL OR replaced_at>$2)
      AND (starts IS NULL OR starts<=$4) AND (ends IS NULL OR ends>$4)
), walk(side,e,d) AS (
    SELECT side,e,0 FROM (VALUES (0,$6::text COLLATE "C"),(1,$7::text COLLATE "C")) seed(side,e)
    WHERE e IS NOT NULL
    UNION
    -- Select by endpoint before filtering kind. A common predicate may
    -- otherwise cause a full scan of facts for each vertex.
    SELECT w.side,x.n,w.d+1 FROM walk w CROSS JOIN LATERAL (
        SELECT obj,kind FROM active WHERE subj=w.e
        UNION ALL SELECT subj,kind FROM active WHERE obj=w.e
        OFFSET 0
    ) x(n,kind)
    WHERE x.kind='fact' AND w.d<CASE WHEN $7 IS NULL THEN $5::integer ELSE ($5+w.side)/2 END
), distances AS (
    SELECT e,min(d) FROM walk WHERE $7 IS NULL AND e<>$6 GROUP BY e
    UNION ALL
    SELECT $7,min(a.d+b.d) FROM walk a JOIN walk b USING(e)
    WHERE $7 IS NOT NULL AND a.side=0 AND b.side=1 HAVING count(*)>0
)
SELECT * FROM distances ORDER BY 1 LIMIT $3
