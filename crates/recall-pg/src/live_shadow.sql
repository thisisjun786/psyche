-- SPDX-License-Identifier: AGPL-3.0-only
-- `live_times` has exactly the documents that stand now.
SELECT seq,ref,(1-distance)::real
FROM (
    SELECT t.seq,t.ref,s.embedding OPERATOR(@vector@.<=>) $3::real[]::@shadow@ AS distance
    FROM psyche_atropos.shadow_vectors s JOIN psyche_atropos.live_times t USING(owner,ref)
    WHERE s.owner=$1 AND t.ref NOT IN (SELECT psyche_atropos.restricted($1,false))
    ORDER BY distance,seq,ref LIMIT $2
) nearest
