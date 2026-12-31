-- SPDX-License-Identifier: AGPL-3.0-only
-- Compare readings across holders, excluding even indirect private bases.
WITH RECURSIVE private(ref) AS (
    SELECT ref FROM psyche_atropos.docs
    WHERE owner=$1 AND NOT fallen AND body->>'visibility'='private'
    UNION SELECT d.child FROM private p JOIN psyche_atropos.dependencies d
        ON d.owner=$1 AND d.source=p.ref AND d.required
), readings AS (
    SELECT holder,pred,obj FROM psyche_atropos.relations
    WHERE owner=$1 AND fiction=$5 AND subj=$4 AND kind='reading'
      AND ref NOT IN (SELECT ref FROM private)
      AND known<=$2 AND (replaced_at IS NULL OR replaced_at>$2)
)
SELECT DISTINCT a.holder,b.holder,a.pred FROM readings a JOIN readings b USING(pred)
WHERE a.holder<b.holder AND a.obj<>b.obj ORDER BY 1,2,3 LIMIT $3
