-- SPDX-License-Identifier: MIT
WITH readings AS (
    SELECT holder,pred,obj FROM psyche_recall.relations
    WHERE owner=$1 AND fiction=$5 AND subj=$4 AND kind='reading'
      AND known<=$2 AND (replaced_at IS NULL OR replaced_at>$2)
)
SELECT DISTINCT a.holder,b.holder,a.pred FROM readings a JOIN readings b USING(pred)
WHERE a.holder<b.holder AND a.obj<>b.obj ORDER BY 1,2,3 LIMIT $3
