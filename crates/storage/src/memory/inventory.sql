WITH original AS (
    SELECT dep_id, input_kind, input_id, consumer_kind, consumer_id, field
    FROM memory.dependencies
    WHERE agent_id=$1 AND holder=$2 AND ended_seq IS NULL AND input_id IS NOT NULL
), projected AS (
    SELECT dep_id, input_kind, input_id, consumer_kind, consumer_id, field
    FROM psyche_links.edges WHERE build=$3
)
SELECT NOT EXISTS (TABLE original EXCEPT ALL TABLE projected)
   AND NOT EXISTS (TABLE projected EXCEPT ALL TABLE original)
