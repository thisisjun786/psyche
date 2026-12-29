-- SPDX-License-Identifier: AGPL-3.0-only
, nearest AS (
    SELECT seq,ref,greatest(0,lo::numeric-$9::bigint,$8::bigint-hi::numeric) AS distance
    FROM visible
)
SELECT seq,ref,(1.0/(1+distance))::real FROM nearest ORDER BY distance,seq,ref LIMIT $7
