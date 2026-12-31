-- SPDX-License-Identifier: AGPL-3.0-only
WITH candidates AS (
    (SELECT seq,ref,0::numeric AS gap FROM psyche_atropos.live_times
     WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,false)) AND numrange(lo,hi,'[]') && numrange($3::bigint,$4::bigint,'[]')
     ORDER BY seq,ref LIMIT $2)
    UNION ALL
    (SELECT seq,ref,$3::bigint-hi::numeric FROM psyche_atropos.live_times
     WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,false)) AND hi<$3 ORDER BY hi DESC,seq,ref LIMIT $2)
    UNION ALL
    (SELECT seq,ref,lo::numeric-$4::bigint FROM psyche_atropos.live_times
     WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,false)) AND lo>$4 ORDER BY lo,seq,ref LIMIT $2)
)
SELECT seq,ref,(1.0/(1+gap))::real FROM candidates ORDER BY gap,seq,ref LIMIT $2
