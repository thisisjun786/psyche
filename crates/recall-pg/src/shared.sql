-- SPDX-License-Identifier: AGPL-3.0-only
WITH live AS NOT MATERIALIZED (
    SELECT seq,names,CASE WHEN subject IS NULL THEN names
        ELSE array_remove(ARRAY[nullif(subject,''),nullif(object,'')],NULL) END AS entities
    FROM psyche_atropos.docs
    WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,true)) AND seq IS NOT NULL AND NOT fallen
      AND coalesce((body->>'fiction')::boolean,false)=$5
      AND (subject IS NOT NULL OR body->>'relation' IS NULL)
      AND known<=$2 AND (replaced_at IS NULL OR replaced_at>$2)
)
-- The indexed names include extra topics on relations. Recheck just the
-- endpoints, with one vote per seed regardless of how many names match.
SELECT c.seq,count(*) FROM live s CROSS JOIN LATERAL (
    SELECT seq FROM live WHERE names && s.entities AND entities && s.entities OFFSET 0
) c WHERE s.seq=ANY($4::bigint[])
GROUP BY c.seq ORDER BY 2 DESC,1 LIMIT $3
