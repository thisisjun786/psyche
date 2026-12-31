-- SPDX-License-Identifier: AGPL-3.0-only
-- The two sets are disjoint. A row below rank k in either cannot win globally.
SELECT seq,ref,(1-distance)::real
FROM (
    (SELECT seq,ref,embedding OPERATOR(@vector@.<=>) $4::real[]::@vector@.vector AS distance
     FROM psyche_atropos.live_vectors WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,false)) AND known<=$3
     ORDER BY distance,seq,ref LIMIT $2)
    UNION ALL
    (SELECT seq,ref,embedding OPERATOR(@vector@.<=>) $4::real[]::@vector@.vector AS distance
     FROM psyche_atropos.docs
     WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,false)) AND NOT fallen AND known<=$3 AND replaced_at>$3 AND embedding IS NOT NULL
       AND (ends IS NULL OR ends>coalesce(starts,'-9223372036854775808'::bigint))
     ORDER BY distance,seq,ref LIMIT $2)
) candidates
ORDER BY distance,seq,ref LIMIT $2
