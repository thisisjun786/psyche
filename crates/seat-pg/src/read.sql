-- SPDX-License-Identifier: AGPL-3.0-only
SELECT r.seq,r.key,r.kind,r.at_ms,r.body,r.parents,r.revisions
FROM psyche_seat.records r JOIN psyche_seat.sources s
  ON s.seat=r.seat AND s.id='record:'||r.seq
WHERE r.seat=$1 AND r.engine=$2 AND r.owner=$3 AND r.seq>$4
  AND hashtext(r.engine)=hashtext($2)
  AND hashtext(r.owner[1])=hashtext(($3::text[])[1])
  AND hashtext(r.owner[2])=hashtext(($3::text[])[2])
  AND hashtext(r.owner[3])=hashtext(($3::text[])[3])
  AND s.fallen IS NULL
ORDER BY r.seq LIMIT $5
