-- SPDX-License-Identifier: AGPL-3.0-only
WITH filled AS (
    UPDATE psyche_atropos.docs d SET shadowed=true
    FROM jsonb_to_recordset($2) AS rows(r jsonb,claim boolean,pos integer)
    WHERE d.owner=$1 AND d.ref=r AND (d.seq IS NOT NULL)=claim
      AND NOT d.fallen AND NOT d.shadowed
    RETURNING d.owner,d.ref,pos
)
INSERT INTO psyche_atropos.shadow_vectors(owner,ref,embedding)
SELECT owner,ref,($3::real[])[pos:pos+$4::integer-1]::@shadow@ FROM filled
