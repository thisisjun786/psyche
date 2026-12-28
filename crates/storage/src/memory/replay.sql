-- The event was checked against the dependency history. The field is
-- canonical metadata, not part of the event, so fetch it by dependency id.
WITH ops AS (
    SELECT change->>'op' AS op, (change->>'dep')::uuid AS dep_id
    FROM memory.graph_events e, jsonb_array_elements(e.changes) change
    WHERE e.agent_id=$1 AND e.holder=$2 AND e.seq=$3
), removed AS (
    DELETE FROM psyche_links.edges p USING ops
    WHERE p.build=$4 AND p.dep_id=ops.dep_id AND ops.op='unlink' RETURNING 1
), added AS (
    INSERT INTO psyche_links.edges
    SELECT $4, d.dep_id, d.input_kind, d.input_id, d.consumer_kind, d.consumer_id, d.field
    FROM ops JOIN memory.dependencies d USING (dep_id)
    WHERE ops.op='link' AND d.agent_id=$1 AND d.holder=$2
    ON CONFLICT DO NOTHING RETURNING 1
)
SELECT (SELECT count(*) FROM ops) = (SELECT count(*) FROM removed) + (SELECT count(*) FROM added)
