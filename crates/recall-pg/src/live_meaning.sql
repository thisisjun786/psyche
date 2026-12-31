-- SPDX-License-Identifier: AGPL-3.0-only
SELECT seq,ref,(1-distance)::real
FROM (
    SELECT seq,ref,embedding OPERATOR(@vector@.<=>) $3::real[]::@vector@.vector AS distance
    FROM psyche_atropos.live_vectors WHERE owner=$1 AND ref NOT IN (SELECT psyche_atropos.restricted($1,false))
    ORDER BY distance,seq,ref LIMIT $2
) nearest
