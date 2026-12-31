-- SPDX-License-Identifier: AGPL-3.0-only
-- Match Period::Link for explicit changes in a replay. Only this rebuildable
-- projection changes. The journal and the time of the decision stay intact.
UPDATE psyche_atropos.verdicts v SET
    earlier=CASE WHEN a.starts>b.starts THEN b.ref ELSE a.ref END,
    later=CASE WHEN a.starts>b.starts THEN a.ref ELSE b.ref END,
    boundary=a.starts,
    standing=CASE WHEN a.starts IS NULL THEN '"undecided"'::jsonb ELSE v.standing END
FROM psyche_atropos.docs a, psyche_atropos.docs b
WHERE v.owner=$1 AND v.standing->>'replaces'='changed'
  AND (v.ref=ANY($2::jsonb[]) OR v.earlier=ANY($2) OR v.later=ANY($2))
  AND a.owner=$1 AND a.ref=v.earlier AND b.owner=$1 AND b.ref=v.later
  AND (a.body->>'revision_state' IS NULL OR b.body->>'revision_state' IS NULL)
  AND (a.starts>b.starts OR (a.starts IS NULL AND b.starts IS NULL
       AND v.boundary IS NULL AND a.body->'kind'=b.body->'kind'))
