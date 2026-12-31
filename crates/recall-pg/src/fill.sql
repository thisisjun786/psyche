-- SPDX-License-Identifier: AGPL-3.0-only
WITH filled AS (
    UPDATE psyche_atropos.docs d
    SET embedding=($3::real[])[pos:pos+$4::integer-1]::@vector@.vector
    FROM jsonb_to_recordset($2) AS rows(r jsonb,claim boolean,pos integer)
    WHERE d.owner=$1 AND d.ref=r AND (d.seq IS NOT NULL)=claim
      AND NOT d.fallen AND d.embedding IS NULL
    RETURNING d.owner,d.ref,d.seq,d.embedding,d.known
)
-- Only rows with a valid, currently standing interval are projected.
INSERT INTO psyche_atropos.live_vectors(owner,ref,seq,embedding,known)
SELECT f.* FROM filled f JOIN psyche_atropos.live_times t USING(owner,ref)
