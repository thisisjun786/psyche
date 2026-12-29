-- SPDX-License-Identifier: AGPL-3.0-only
-- The caller already holds the seat row. UNION visits a shared descendant
-- once even when several of its parents are in the same withdrawal.
WITH RECURSIVE affected(id, seq) AS (
    SELECT id, 0::bigint FROM psyche_seat.sources
    WHERE seat = $1 AND id = $2 AND fallen IS NULL
    UNION
    SELECT 'record:' || e.child, e.child
    FROM affected a JOIN psyche_seat.edges e ON e.seat = $1 AND e.parent = a.id
),
ordered AS (
    -- One exact lookup per distinct affected id. The lateral limit keeps
    -- the recursive result on the outside even without table statistics.
    -- The locked seat keeps each tuple stable for this statement only.
    SELECT live.ctid, row_number() OVER (ORDER BY a.seq) AS position
    FROM affected a
    CROSS JOIN LATERAL (
        SELECT s.ctid FROM psyche_seat.sources s
        WHERE s.seat = $1 AND s.id = a.id AND s.fallen IS NULL
        LIMIT 1
    ) live
),
marked AS (
    -- Migration 003 clears each newly fallen record body on this update,
    -- including the root (whose ordering position uses a synthetic seq).
    UPDATE psyche_seat.sources s
    SET fallen = (SELECT last_fall FROM psyche_seat.seats WHERE id = $1) + o.position
    FROM ordered o WHERE s.ctid = o.ctid
    RETURNING s.fallen
)
UPDATE psyche_seat.seats SET last_fall = last_fall + (SELECT count(*) FROM marked)
WHERE id = $1
RETURNING (SELECT count(*) FROM marked)
