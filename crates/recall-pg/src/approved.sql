-- SPDX-License-Identifier: AGPL-3.0-only
-- Walk the standing chain across any number of intervening edits. A draft
-- alone cannot revoke approval. An explicit retraction of the approval can.
, successors(root,ref) AS (
    SELECT ref,ref FROM scoped WHERE body->>'revision_state'='approved'
    UNION
    SELECT s.root,e.new_ref FROM successors s JOIN psyche_atropos.edges e
        ON e.owner=$1 AND e.old_ref=s.ref
    WHERE ($2 IS NULL OR e.known<=$2)
      AND e.kind IN ('changed','ended','reread','corrected')
), visible AS NOT MATERIALIZED (
    SELECT * FROM scoped d WHERE body->>'revision_state'='approved'
    AND NOT EXISTS (
        SELECT FROM successors s JOIN psyche_atropos.docs n ON n.owner=$1 AND n.ref=s.ref
        WHERE s.root=d.ref AND s.ref<>s.root AND n.body->>'revision_state'='approved'
          AND n.ref NOT IN (SELECT psyche_atropos.restricted($1,false))
    ) AND NOT EXISTS (
        SELECT FROM psyche_atropos.edges e WHERE e.owner=$1 AND e.old_ref=d.ref
          AND e.kind IN ('ended','corrected') AND ($2 IS NULL OR e.known<=$2)
          AND e.new_ref NOT IN (SELECT psyche_atropos.restricted($1,false))
    )
)
