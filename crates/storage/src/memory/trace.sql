-- Deduplicate the frontier by typed identity, never by UUID alone. Return
-- every edge even if more than one path reaches the same consumer.
WITH RECURSIVE reached(kind,id) AS (
    VALUES ($2::text, $3::uuid)
    UNION
    SELECT e.consumer_kind, e.consumer_id
    FROM reached r JOIN psyche_links.edges e
        ON e.build=$1 AND e.input_kind=r.kind AND e.input_id=r.id
)
SELECT e.dep_id,e.input_kind,e.input_id,e.consumer_kind,e.consumer_id,e.field
FROM reached r JOIN psyche_links.edges e
    ON e.build=$1 AND e.input_kind=r.kind AND e.input_id=r.id
ORDER BY e.dep_id
