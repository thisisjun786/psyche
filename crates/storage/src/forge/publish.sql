-- SPDX-License-Identifier: AGPL-3.0-only
-- A rewritten history has new commits. Documents and merges point to those, while
-- checks and reviews stay with the commit that was really looked at.
WITH published AS (
    UPDATE psyche_forge.repositories SET generation=$2, refs=$3
    WHERE generation=$1 RETURNING name
), remap AS (
    SELECT * FROM unnest($4::text[], $5::text[]) AS m(old_id, new_id)
), documents AS (
    UPDATE psyche_forge.versions v SET commit=new_id
    FROM published, remap WHERE v.repository=name AND v.commit=old_id
), merges AS (
    UPDATE psyche_forge.pulls p
    SET merged_head=coalesce((SELECT new_id FROM remap WHERE old_id=p.merged_head), p.merged_head),
        merge_commit=coalesce((SELECT new_id FROM remap WHERE old_id=p.merge_commit), p.merge_commit)
    FROM published WHERE p.repository=name AND p.merge_commit IS NOT NULL
)
SELECT name FROM published
