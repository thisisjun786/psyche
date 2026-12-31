-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE inside(e,d) AS (
    SELECT $6::text COLLATE "C",0
    UNION
    SELECT x.subj,i.d+1 FROM inside i CROSS JOIN LATERAL (
        SELECT r.subj,r.pred,r.kind FROM psyche_atropos.relations r
        WHERE r.owner=$1 AND r.ref NOT IN (SELECT psyche_atropos.restricted($1,true)) AND r.fiction=$8 AND r.obj=i.e AND r.known<=$2
          AND (r.starts IS NULL OR r.starts<=$4) AND (r.ends IS NULL OR r.ends>$4)
          AND (r.replaced_at IS NULL OR r.replaced_at>$2 OR NOT EXISTS (
              SELECT FROM psyche_atropos.edges e WHERE e.owner=$1 AND e.old_ref=r.ref AND e.known<=$2
                AND (e.kind IN ('corrected','reread') OR (e.kind IN ('changed','ended') AND e.boundary<=$4))
          )) OFFSET 0
    ) x WHERE i.d<$5::integer AND x.pred=$7 AND x.kind='fact'
)
SELECT e,min(d) FROM inside WHERE d>0 GROUP BY e ORDER BY e LIMIT $3
