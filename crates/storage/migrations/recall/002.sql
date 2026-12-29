-- SPDX-License-Identifier: AGPL-3.0-only
CREATE TABLE psyche_recall.verdicts (
    owner text REFERENCES psyche_recall.marks ON DELETE CASCADE,
    ref jsonb,
    earlier jsonb NOT NULL,
    later jsonb NOT NULL,
    standing jsonb NOT NULL,
    boundary bigint,
    learned_at bigint NOT NULL,
    PRIMARY KEY(owner,ref)
);

CREATE VIEW psyche_recall.edges AS
WITH decisions AS (
    SELECT owner,earlier,later,coalesce(standing->>'replaces',standing#>>'{}') AS kind,boundary,ref,learned_at
    FROM psyche_recall.verdicts v WHERE NOT EXISTS(
        SELECT FROM psyche_recall.falls f WHERE f.owner=v.owner AND f.ref=v.ref)
    UNION ALL
    SELECT owner,replaces,ref,body#>>'{replaces,why}',starts,NULL,known
    FROM psyche_recall.docs WHERE replaces IS NOT NULL AND body->>'kind' IN ('reading','page')
)
SELECT v.owner,a.seq AS earlier,b.seq AS later,greatest(a.known,b.known,v.learned_at) AS known,v.kind,v.boundary,v.ref
FROM decisions v
JOIN psyche_recall.docs a ON a.owner=v.owner AND a.ref=v.earlier
JOIN psyche_recall.docs b ON b.owner=v.owner AND b.ref=v.later
WHERE NOT a.fallen AND NOT b.fallen AND a.body->'fiction'=b.body->'fiction'
  AND a.seq<>b.seq AND (v.ref IS NOT NULL OR
      (a.body->'kind'=b.body->'kind' AND a.body->'holder'=b.body->'holder'));
