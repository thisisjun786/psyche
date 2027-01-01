-- SPDX-License-Identifier: AGPL-3.0-only
SELECT seq,ref,(1-distance)::real
FROM (
    SELECT v.seq,v.ref,s.embedding OPERATOR(@vector@.<=>) $8::real[]::@shadow@ AS distance
    FROM visible v JOIN psyche_atropos.shadow_vectors s ON s.owner=$1 AND s.ref=v.ref
    ORDER BY distance,seq,ref LIMIT $7
) nearest
