-- SPDX-License-Identifier: AGPL-3.0-only
-- A missing edge would stop the withdrawal walk early. Compare both ways,
-- including roots with no record of their own and already erased copies.
WITH expected AS (
    SELECT seat, unnest(parents) AS parent, seq AS child FROM psyche_seat.records
), actual AS (
    SELECT seat, parent, child FROM psyche_seat.edges
)
SELECT EXISTS (
    (TABLE expected EXCEPT TABLE actual)
    UNION ALL
    (TABLE actual EXCEPT TABLE expected)
) OR EXISTS (
    SELECT FROM psyche_seat.records r
    LEFT JOIN psyche_seat.sources s ON s.seat=r.seat AND s.id='record:'||r.seq
    WHERE s.id IS NULL OR (s.fallen IS NOT NULL AND r.body<>'')
) OR EXISTS (
    SELECT FROM actual e
    LEFT JOIN psyche_seat.sources p ON p.seat=e.seat AND p.id=e.parent
    JOIN psyche_seat.sources c ON c.seat=e.seat AND c.id='record:'||e.child
    WHERE p.id IS NULL OR (p.fallen IS NOT NULL AND c.fallen IS NULL)
)
OR EXISTS (
    SELECT FROM psyche_seat.memories m
    LEFT JOIN psyche_seat.sources s ON s.seat=m.seat AND s.id=m.source
    WHERE s.id IS NULL OR (s.fallen IS NOT NULL AND m.payload IS NOT NULL)
)
