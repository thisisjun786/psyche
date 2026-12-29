-- SPDX-License-Identifier: AGPL-3.0-only
-- Older lines have no "of" key. Only new writes need a shape check.
-- Lineage is deliberately separate from withdrawal dependencies.
ALTER TABLE psyche_recall.docs ADD CONSTRAINT line_origin CHECK (
    NOT (body ? 'of') OR (
        seq IS NULL AND body#>>'{of,kind}' IN ('copy','relay')
        AND jsonb_typeof(body#>'{of,source,id}')='string'
        AND jsonb_typeof(body#>'{of,source,revision}')='number'
    ) IS TRUE
) NOT VALID;
