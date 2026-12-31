-- SPDX-License-Identifier: AGPL-3.0-only
WITH candidates AS NOT MATERIALIZED (
    SELECT seq,subj,pred,obj,starts,ends,kind FROM psyche_atropos.relations
    WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,true)) AND fiction=$5
      AND known<=$2 AND (replaced_at IS NULL OR replaced_at>$2)
      AND (ends IS NULL OR ends>coalesce(starts,'-9223372036854775808'::bigint))
)
-- Each predicate contributes at most the first k matching left endpoints.
-- Keep their sequence order so the index scan can stop at that prefix.
SELECT pairs.* FROM (SELECT DISTINCT unnest($4::text[]) AS p) predicates
CROSS JOIN LATERAL (
    SELECT a.seq,b.seq FROM (
        SELECT * FROM candidates WHERE kind='fact' AND pred=p ORDER BY seq OFFSET 0
    ) a CROSS JOIN LATERAL (
        SELECT * FROM candidates WHERE subj=a.subj OFFSET 0
    ) b
    WHERE b.kind='fact' AND b.pred=a.pred AND a.seq<b.seq AND a.obj<>b.obj
      AND (a.ends IS NULL OR b.starts IS NULL OR b.starts<a.ends)
      AND (b.ends IS NULL OR a.starts IS NULL OR a.starts<b.ends)
    ORDER BY 1,2 LIMIT $3
) pairs ORDER BY 1,2 LIMIT $3
