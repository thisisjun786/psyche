-- SPDX-License-Identifier: AGPL-3.0-only
WITH incident AS (
    SELECT earlier,later FROM psyche_atropos.verdicts
    WHERE owner=$1 AND (earlier=ANY($2::jsonb[]) OR later=ANY($2) OR ref=ANY($2))
    UNION ALL
    SELECT replaces,ref FROM psyche_atropos.docs
    WHERE owner=$1 AND replaces=ANY($2)
    UNION ALL
    SELECT replaces,ref FROM psyche_atropos.docs
    WHERE owner=$1 AND ref=ANY($2) AND replaces IS NOT NULL
), targets AS (
    SELECT earlier AS ref FROM incident UNION SELECT later FROM incident
    UNION SELECT unnest($3::jsonb[])
), pairs AS (
    SELECT e.earlier AS seq,e.later AS peer,e.known,e.kind,e.boundary
    FROM targets t CROSS JOIN LATERAL (
        SELECT * FROM psyche_atropos.edges WHERE owner=$1 AND old_ref=t.ref OFFSET 0
    ) e
    UNION ALL
    SELECT e.later,e.earlier,e.known,e.kind,e.boundary
    FROM targets t CROSS JOIN LATERAL (
        SELECT * FROM psyche_atropos.edges WHERE owner=$1 AND new_ref=t.ref
          AND kind IN ('repeats','undecided') OFFSET 0
    ) e
), state AS (
    SELECT seq,
        min(peer) FILTER (WHERE kind IN ('changed','ended','corrected','reread')) AS successor,
        min(known) FILTER (WHERE kind IN ('changed','ended','corrected','reread')) AS learned,
        min(boundary) FILTER (WHERE kind IN ('changed','ended')) AS closed,
        array_agg(DISTINCT peer ORDER BY peer) FILTER (WHERE kind='undecided') AS disputed,
        array_agg(DISTINCT peer ORDER BY peer) FILTER (WHERE kind='repeats') AS same
    FROM pairs GROUP BY seq
), affected AS (
    SELECT d.seq,s.successor,s.learned,s.closed,
           coalesce(s.disputed,'{}') AS disputed,coalesce(s.same,'{}') AS same
    FROM targets t JOIN psyche_atropos.docs d ON d.owner=$1 AND d.ref=t.ref
    LEFT JOIN state s ON s.seq=d.seq
    WHERE d.seq IS NOT NULL AND NOT d.fallen
      AND (d.replaced_by,d.replaced_at,d.closed_at,d.undecided,d.repeats)
        IS DISTINCT FROM (s.successor,s.learned,s.closed,coalesce(s.disputed,'{}'),coalesce(s.same,'{}'))
)
UPDATE psyche_atropos.docs d SET replaced_by=a.successor,replaced_at=a.learned,
    closed_at=a.closed,undecided=a.disputed,repeats=a.same
FROM affected a WHERE d.owner=$1 AND d.seq=a.seq
