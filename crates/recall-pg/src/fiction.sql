-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE simulated(ref) AS (
    SELECT d.ref FROM psyche_atropos.docs d WHERE d.owner=$1 AND d.ref=ANY($2::jsonb[])
      AND (d.body->>'fiction'='true' OR EXISTS(
        SELECT FROM unnest(d.parents) p JOIN psyche_atropos.docs parent
          ON parent.owner=$1 AND parent.ref=p WHERE parent.body->>'fiction'='true'))
    UNION
    SELECT child FROM simulated p CROSS JOIN LATERAL (
        SELECT child FROM psyche_atropos.dependencies d
        WHERE d.owner=$1 AND d.required AND d.source=p.ref OFFSET 0
    ) children
)
UPDATE psyche_atropos.docs d SET body=jsonb_set(body,'{fiction}','true') FROM simulated s
WHERE d.owner=$1 AND d.body->>'fiction'='false' AND d.ref=s.ref RETURNING d.ref
