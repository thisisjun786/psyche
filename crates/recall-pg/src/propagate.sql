-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE touched(ref) AS (
    SELECT unnest($2::jsonb[])
    UNION
    SELECT child FROM psyche_atropos.dependencies
    WHERE owner=$1 AND source=ANY($3::jsonb[]) AND NOT required
), down(ref) AS (
    SELECT unnest($3::jsonb[])
    UNION
    SELECT d.ref FROM touched t JOIN psyche_atropos.docs d ON d.owner=$1 AND d.ref=t.ref
    WHERE NOT d.fallen AND (
      (SELECT true FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref=d.ref)
      OR EXISTS(SELECT FROM unnest(d.parents) p WHERE
        (SELECT true FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref=p))
      -- A superseded quote invalidates the whole claim, even with other support.
      OR EXISTS(SELECT FROM unnest(d.evidence) e JOIN psyche_atropos.falls f
        ON f.owner=$1 AND f.ref=jsonb_build_object('retired',e))
      OR (cardinality(d.evidence)>0 AND NOT EXISTS (
        SELECT FROM unnest(d.evidence) e WHERE (
          SELECT true FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref=e) IS NULL)))
    UNION
    -- A verdict may arrive after an endpoint has already fallen.
    SELECT v.ref FROM psyche_atropos.verdicts v
    WHERE v.owner=$1 AND v.ref=ANY($2) AND EXISTS (
        SELECT FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref IN (v.ref,v.earlier,v.later))
    UNION
    SELECT child FROM down p CROSS JOIN LATERAL (
        SELECT child FROM psyche_atropos.dependencies d
        WHERE d.owner=$1 AND d.required AND d.source=p.ref
        UNION ALL
        SELECT v.ref FROM psyche_atropos.verdicts v
        WHERE v.owner=$1 AND (v.earlier=p.ref OR v.later=p.ref)
        OFFSET 0
    ) children
), saved AS (
    INSERT INTO psyche_atropos.falls SELECT $1,ref FROM down ON CONFLICT DO NOTHING
), unlinked AS (
    DELETE FROM psyche_atropos.dependencies d USING down
    WHERE d.owner=$1 AND d.child=down.ref
)
-- erase_doc clears replaces. Preserve its old target for this transaction only.
UPDATE psyche_atropos.docs d SET fallen=true FROM down
WHERE d.owner=$1 AND NOT d.fallen AND d.ref=down.ref RETURNING d.ref,old.replaces
