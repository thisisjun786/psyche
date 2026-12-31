-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE down(ref) AS (
    SELECT child FROM psyche_atropos.dependencies d
    WHERE owner=$1 AND NOT required AND source->>'id'=$4
      AND NOT EXISTS (SELECT FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref=d.source)
    UNION
    SELECT c.child FROM down p CROSS JOIN LATERAL (
        SELECT child FROM psyche_atropos.dependencies
        WHERE owner=$1 AND source=p.ref AND required OFFSET 0
    ) c
), affected AS MATERIALIZED (
    SELECT ref FROM down LIMIT $3::bigint+1
), redraw(ref) AS (
    SELECT a.ref FROM affected a WHERE EXISTS (
        SELECT FROM psyche_atropos.dependencies d
        WHERE d.owner=$1 AND d.child=a.ref AND (
            (NOT d.required AND d.source->>'id'<>$4 AND NOT EXISTS (
                SELECT FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref=d.source))
            OR (d.required AND NOT EXISTS (SELECT FROM affected x WHERE x.ref=d.source)
                AND EXISTS (SELECT FROM psyche_atropos.docs p WHERE p.owner=$1 AND p.ref=d.source AND NOT p.fallen))
        )
    )
    UNION
    SELECT c.child FROM redraw p CROSS JOIN LATERAL (
        SELECT child FROM psyche_atropos.dependencies
        WHERE owner=$1 AND source=p.ref AND required OFFSET 0
    ) c JOIN affected a ON a.ref=c.child
)
SELECT d.seq,r.ref IS NOT NULL,d.known<=$2
FROM affected a JOIN psyche_atropos.docs d ON d.owner=$1 AND d.ref=a.ref AND NOT d.fallen
LEFT JOIN redraw r ON r.ref=a.ref ORDER BY d.seq
