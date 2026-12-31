-- SPDX-License-Identifier: AGPL-3.0-only
, intervals AS NOT MATERIALIZED (
    SELECT e.*, CASE WHEN starts IS NULL AND stop IS NULL THEN coalesce(uttered,known)
        ELSE coalesce(starts,'-9223372036854775808'::bigint) END AS lo,
        CASE WHEN starts IS NULL AND stop IS NULL THEN coalesce(uttered,known)
             WHEN stop IS NULL THEN 9223372036854775807
             ELSE nullif(stop,'-9223372036854775808'::bigint)-1 END AS hi
    FROM effective e
), scoped AS NOT MATERIALIZED (
    SELECT * FROM intervals WHERE ref NOT IN (SELECT psyche_atropos.restricted($1,false))
      AND lo<=hi AND (NOT $4::boolean OR (lo<=$6::bigint AND hi>=$5::bigint))
)
