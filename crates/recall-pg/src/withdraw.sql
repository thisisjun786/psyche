-- SPDX-License-Identifier: AGPL-3.0-only
-- The seat withdraws an ID at every revision, even if the original is absent.
-- Materialize exact keys for the dependency walk and for evidence filtering.
WITH ids AS (SELECT r->>'id' AS id FROM unnest($2::jsonb[]) r),
withdrawn(ref) AS (
    SELECT unnest($2)
    UNION SELECT d.ref FROM ids JOIN psyche_atropos.docs d ON d.ref->>'id'=ids.id
        WHERE d.owner=$1 AND d.seq IS NULL
    UNION SELECT d.source FROM ids JOIN psyche_atropos.dependencies d ON d.source->>'id'=ids.id
        WHERE d.owner=$1 AND NOT d.required
    UNION SELECT r FROM unnest($3::jsonb[]) r WHERE EXISTS (
        SELECT FROM psyche_atropos.falls f WHERE f.owner=$1 AND f.ref->>'id'=r->>'id')
)
INSERT INTO psyche_atropos.falls SELECT $1,ref FROM withdrawn
ON CONFLICT DO NOTHING RETURNING ref
