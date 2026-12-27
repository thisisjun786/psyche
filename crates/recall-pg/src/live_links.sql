-- SPDX-License-Identifier: MIT
WITH seeds AS (
    SELECT d.ref,d.seq,d.names,d.evidence,d.parents,d.body->>'speaker' AS speaker
    FROM psyche_recall.live_times t JOIN psyche_recall.docs d USING(owner,ref)
    WHERE t.owner=$1 AND t.ref=ANY($3::jsonb[])
), direct AS (
    SELECT unnest(names) AS name FROM seeds
    UNION SELECT lower(trim(speaker)) FROM seeds WHERE trim(speaker)<>''
    UNION SELECT lower(trim(n)) FROM unnest($4::text[]) n WHERE trim(n)<>''
), frontier AS (
    SELECT name,2 AS strength FROM direct
    UNION ALL
    SELECT DISTINCT neighbor,1 FROM direct JOIN psyche_recall.live_names USING(name)
    WHERE owner=$1 AND neighbor IS NOT NULL AND neighbor NOT IN (SELECT name FROM direct)
), sources AS (
    SELECT ref AS source,false AS required FROM seeds WHERE seq IS NULL
    UNION SELECT unnest(evidence),false FROM seeds
    UNION SELECT unnest(parents),true FROM seeds
    UNION SELECT ref,true FROM seeds WHERE seq IS NOT NULL
), evidence_hits AS (
    SELECT child FROM sources JOIN psyche_recall.dependencies USING(source,required)
    WHERE owner=$1 AND (required OR (SELECT true FROM psyche_recall.falls f
                                    WHERE f.owner=$1 AND f.ref=sources.source) IS NULL)
    UNION SELECT unnest(parents) FROM seeds
), related AS (
    SELECT h.seq,f.strength/sqrt(h.frequency) AS weight
    FROM frontier f CROSS JOIN LATERAL (
        SELECT seq,frequency FROM (
            SELECT seq,count(*) OVER () AS frequency FROM psyche_recall.live_names
            WHERE owner=$1 AND name=f.name
        ) list WHERE seq NOT IN (SELECT seq FROM seeds WHERE seq IS NOT NULL)
        ORDER BY seq LIMIT $2
    ) h
    UNION ALL
    SELECT t.seq,3 FROM evidence_hits e JOIN psyche_recall.live_times t ON t.owner=$1 AND t.ref=e.child
    WHERE t.seq IS NOT NULL AND t.ref<>ALL($3)
)
SELECT seq,NULL::jsonb,max(weight)::real AS score FROM related
GROUP BY seq ORDER BY score DESC,seq LIMIT $2
