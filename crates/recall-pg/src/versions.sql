-- SPDX-License-Identifier: AGPL-3.0-only
WITH RECURSIVE effective AS NOT MATERIALIZED (
    SELECT d.*,least(ends,CASE WHEN $2::bigint IS NULL THEN closed_at
        WHEN replaced_at<=$2 THEN (
            SELECT min(s.boundary) FROM psyche_atropos.edges s
            WHERE s.owner=$1 AND s.old_ref=d.ref AND s.known<=$2
              AND s.kind IN ('changed','ended')
        ) END) AS stop
    FROM psyche_atropos.docs d
    WHERE owner=$1 AND NOT fallen AND ($2 IS NULL OR known<=$2)
      AND ($3::boolean OR replaced_at IS NULL OR replaced_at>$2)
)
