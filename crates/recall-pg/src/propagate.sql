-- SPDX-License-Identifier: MIT
WITH RECURSIVE touched(ref) AS (
    SELECT unnest($2::jsonb[])
    UNION
    SELECT child FROM psyche_recall.dependencies
    WHERE owner=$1 AND source=ANY($3::jsonb[]) AND NOT required
), down(ref) AS (
    SELECT unnest($3::jsonb[])
    UNION
    SELECT d.ref FROM touched t JOIN psyche_recall.docs d ON d.owner=$1 AND d.ref=t.ref
    WHERE NOT d.fallen AND (
      (SELECT true FROM psyche_recall.falls f WHERE f.owner=$1 AND f.ref=d.ref)
      OR EXISTS(SELECT FROM unnest(d.parents) p WHERE
        (SELECT true FROM psyche_recall.falls f WHERE f.owner=$1 AND f.ref=p))
      OR (cardinality(d.evidence)>0 AND NOT EXISTS (
        SELECT FROM unnest(d.evidence) e WHERE (
          SELECT true FROM psyche_recall.falls f WHERE f.owner=$1 AND f.ref=e) IS NULL)))
    UNION
    SELECT child FROM down p CROSS JOIN LATERAL (
        SELECT child FROM psyche_recall.dependencies d
        WHERE d.owner=$1 AND d.required AND d.source=p.ref OFFSET 0
    ) children
), saved AS (
    INSERT INTO psyche_recall.falls SELECT $1,ref FROM down ON CONFLICT DO NOTHING
), unlinked AS (
    DELETE FROM psyche_recall.dependencies d USING down
    WHERE d.owner=$1 AND d.child=down.ref
)
-- erase_doc clears replaces. Preserve its old target for this transaction only.
UPDATE psyche_recall.docs d SET fallen=true FROM down
WHERE d.owner=$1 AND NOT d.fallen AND d.ref=down.ref RETURNING d.ref,old.replaces
