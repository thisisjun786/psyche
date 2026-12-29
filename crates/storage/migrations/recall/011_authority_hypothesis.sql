-- SPDX-License-Identifier: AGPL-3.0-only
-- Only original lines and Claim kinds enter search. Methods and hypotheses
-- stay in the commit seat. Withdrawal scrubs either document to an empty body.
ALTER TABLE psyche_recall.docs ADD CONSTRAINT searchable_document_kind CHECK (
    CASE
        -- A stretch high-water mark prevents a delayed writer from restoring a deleted line.
        WHEN fallen AND ref ? 'journal' THEN seq IS NULL
            AND jsonb_typeof(ref->'journal') = 'string' AND ref - 'journal' = '{}'::jsonb
            AND jsonb_typeof(body->'revision') = 'number' AND body - 'revision' = '{}'::jsonb
        WHEN fallen THEN body = '{}'::jsonb
        WHEN seq IS NULL THEN NOT (body ? 'kind') AND body->'source' = ref
        ELSE body->>'kind' IN ('fact', 'event', 'hearsay', 'opinion', 'reading', 'page')
    END IS TRUE
);
