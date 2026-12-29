-- SPDX-License-Identifier: AGPL-3.0-only
-- Preserve which commits were actually reviewed. Only the navigable pointers
-- follow sanitized descendants, atomically with their new repository.
WITH published AS (
    UPDATE psyche_forge.repositories SET generation=$2, refs=$3
    WHERE generation=$1 RETURNING name
), remap AS (
    SELECT * FROM unnest($4::text[], $5::text[]) AS m(old_id, new_id)
), moved AS (
    UPDATE psyche_forge.reviews r
    SET visible_base=coalesce((SELECT new_id FROM remap WHERE old_id=r.visible_base),r.visible_base),
        visible_head=coalesce((SELECT new_id FROM remap WHERE old_id=r.visible_head),r.visible_head)
    FROM psyche_forge.issues i JOIN published p ON i.repository=p.name
    WHERE i.id=r.issue AND EXISTS (SELECT FROM remap WHERE old_id IN (r.visible_base,r.visible_head))
)
SELECT name FROM published
