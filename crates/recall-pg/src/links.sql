-- SPDX-License-Identifier: MIT
, seeds AS (
    SELECT ref,seq,names,evidence,parents,body->>'speaker' AS speaker FROM visible WHERE ref=ANY($8::jsonb[])
), direct AS (
    SELECT unnest(names) AS name FROM seeds
    UNION SELECT lower(trim(speaker)) FROM seeds WHERE trim(speaker)<>''
    UNION SELECT lower(trim(n)) FROM unnest($9::text[]) n WHERE trim(n)<>''
), adjacent AS (
    SELECT DISTINCT CASE WHEN subject IN (SELECT name FROM direct) THEN object ELSE subject END AS name
    FROM visible WHERE subject IS NOT NULL AND names && ARRAY(SELECT name FROM direct)
      AND (subject IN (SELECT name FROM direct) OR object IN (SELECT name FROM direct))
), frontier AS (
    SELECT name,2 AS strength FROM direct
    UNION ALL SELECT name,1 FROM adjacent WHERE name NOT IN (SELECT name FROM direct)
), sources AS (
    SELECT ref FROM seeds WHERE seq IS NULL
    UNION SELECT unnest(evidence) FROM seeds
    EXCEPT SELECT ref FROM psyche_recall.falls WHERE owner=$1
), related AS (
    SELECT seq,ref,strength/sqrt(count(*) OVER(PARTITION BY name)) AS weight
    FROM visible CROSS JOIN LATERAL unnest(names) AS n(name)
    JOIN frontier USING(name)
    WHERE seq IS NOT NULL AND names && ARRAY(SELECT name FROM frontier)
    UNION ALL
    SELECT seq,ref,3 FROM visible WHERE seq IS NOT NULL AND evidence && ARRAY(SELECT ref FROM sources)
    UNION ALL
    SELECT seq,ref,3 FROM visible WHERE seq IS NOT NULL AND ref IN (SELECT unnest(parents) FROM seeds)
    UNION ALL
    SELECT seq,ref,3 FROM visible WHERE seq IS NOT NULL AND cardinality(parents)>0 AND parents && ARRAY(
            SELECT ref FROM seeds WHERE seq IS NOT NULL UNION SELECT unnest(parents) FROM seeds)
)
SELECT seq,ref,max(weight)::real AS score FROM related WHERE ref<>ALL($8)
GROUP BY seq,ref ORDER BY score DESC,seq LIMIT $7
