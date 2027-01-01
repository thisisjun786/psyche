-- SPDX-License-Identifier: AGPL-3.0-only
-- The width is checked before this runs. Cosine distance ignores the length.
WITH moved AS (
    UPDATE psyche_atropos.docs d SET shadowed=true
    WHERE d.owner=$1 AND NOT d.fallen AND NOT d.shadowed AND d.embedding IS NOT NULL
    RETURNING d.owner,d.ref,d.embedding
)
INSERT INTO psyche_atropos.shadow_vectors(owner,ref,embedding)
SELECT owner,ref,embedding::@shadow@ FROM moved
