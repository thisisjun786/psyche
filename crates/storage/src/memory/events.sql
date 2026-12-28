-- A receipt for every sequence, including changes to description bindings.
-- Compare multisets, including ended links, so even a link and its later unlink
-- cannot hide a missing event, duplicate operation or conflicting payload.
WITH events AS (
    SELECT seq, changes FROM memory.graph_events WHERE agent_id=$1 AND holder=$2
        AND seq > $3 AND seq <= $4
), expected AS (
    SELECT at.seq, jsonb_build_object('op', at.op, 'dep', d.dep_id,
        'input', d.input_id, 'ikind', d.input_kind,
        'consumer', d.consumer_id, 'ckind', d.consumer_kind) AS change
    FROM memory.dependencies d
    CROSS JOIN LATERAL (VALUES (d.from_seq,'link'),(d.ended_seq,'unlink')) at(seq,op)
    WHERE d.agent_id=$1 AND d.holder=$2 AND d.input_id IS NOT NULL
        AND at.seq > $3 AND at.seq <= $4
), actual AS (
    SELECT seq, jsonb_array_elements(changes) AS change FROM events
)
SELECT (SELECT count(*) FROM events) = $4 - $3
    AND NOT EXISTS (SELECT FROM memory.graph_events WHERE agent_id=$1 AND holder=$2 AND seq>$4)
    AND NOT EXISTS (SELECT FROM memory.dependencies WHERE agent_id=$1 AND holder=$2
        AND (from_seq<1 OR from_seq>$4 OR ended_seq>$4))
    AND NOT EXISTS (TABLE expected EXCEPT ALL TABLE actual)
    AND NOT EXISTS (TABLE actual EXCEPT ALL TABLE expected)
