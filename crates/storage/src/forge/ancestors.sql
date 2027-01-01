-- SPDX-License-Identifier: AGPL-3.0-only
-- Bind the entire made_from chain while it still exists. A later restore
-- may predate the record or the link which established its provenance.
WITH RECURSIVE ancestors(seat, id) AS (
    SELECT id, $2::text FROM psyche_seat.seats WHERE name=$1
    UNION
    SELECT e.seat, e.parent FROM ancestors a
    JOIN psyche_seat.edges e ON e.seat=a.seat AND a.id='record:'||e.child
)
SELECT a.id, s.id IS NOT NULL AND s.fallen IS NULL
FROM ancestors a LEFT JOIN psyche_seat.sources s ON s.seat=a.seat AND s.id=a.id
