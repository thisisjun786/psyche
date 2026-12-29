-- SPDX-License-Identifier: AGPL-3.0-only
SELECT cursor,key FROM psyche_seat.completions
WHERE seat=$1 AND engine=$2 AND owner=$3 AND cursor>$4
  AND hashtext(engine)=hashtext($2)
  AND hashtext(owner[1])=hashtext(($3::text[])[1])
  AND hashtext(owner[2])=hashtext(($3::text[])[2])
  AND hashtext(owner[3])=hashtext(($3::text[])[3])
ORDER BY cursor LIMIT $5
