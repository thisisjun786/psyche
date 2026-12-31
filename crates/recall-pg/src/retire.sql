-- SPDX-License-Identifier: AGPL-3.0-only
-- A plain original in falls withdraws its id forever. Wrap the exact revision
-- so a late citation can be rejected without matching the id-wide lookup.
WITH originals(ref) AS (
    SELECT DISTINCT unnest($2::jsonb[])
), saved AS (
    INSERT INTO psyche_atropos.falls
    SELECT $1,jsonb_build_object('retired',ref) FROM originals ON CONFLICT DO NOTHING
), scrubbed AS (
    -- Keep the document key even when retirement precedes the first line.
    -- Both apply and supplement insert lines with ON CONFLICT DO NOTHING.
    INSERT INTO psyche_atropos.docs AS d(owner,ref,body,known,names,evidence,parents,words,fallen)
    SELECT $1,ref,'{}',0,'{}','{}','{}','',true FROM originals
    ON CONFLICT (owner,ref) DO UPDATE SET fallen=true WHERE NOT d.fallen
)
SELECT DISTINCT child FROM psyche_atropos.dependencies
WHERE owner=$1 AND source=ANY($2)
