-- SPDX-License-Identifier: AGPL-3.0-only
, seeds AS (
    SELECT ref,seq,names,evidence,parents,body->>'speaker' AS speaker FROM visible WHERE ref=ANY($8::jsonb[])
), hints AS (
    SELECT unnest(names) AS name FROM seeds
    UNION SELECT psyche_atropos.stem(lower(trim(speaker))) FROM seeds WHERE trim(speaker)<>''
    UNION SELECT psyche_atropos.stem(lower(trim(n))) FROM unnest($9::text[]) n WHERE trim(n)<>''
), identities AS (
    SELECT subject AS a,object AS b,body#>>'{relation,predicate}' AS pred
    FROM scoped d WHERE subject<>'' AND object<>''
      AND body#>>'{relation,predicate}' IN ('same_as','not_same_as','document_link')
      AND body->>'fiction' IS DISTINCT FROM 'true'
      AND (replaced_at IS NULL OR replaced_at>$2)
      AND (cardinality(undecided)=0 OR NOT EXISTS (
          SELECT FROM psyche_atropos.edges e WHERE e.owner=$1 AND e.kind='undecided'
            AND d.ref IN (e.old_ref,e.new_ref) AND ($2 IS NULL OR e.known<=$2)
      ))
), namesakes(a,b) AS (
    SELECT a,b FROM identities WHERE pred<>'not_same_as'
    UNION ALL
    -- A short filename identifies only a unique visible path.
    SELECT split_part(b,'/',-1),min(b) FROM identities
    WHERE pred='document_link' AND b LIKE '%/_%'
    GROUP BY 1 HAVING count(DISTINCT b)=1
), aliases(seed,name) AS (
    SELECT name,name FROM hints
    UNION
    SELECT r.seed,CASE WHEN e.a=r.name THEN e.b ELSE e.a END
    FROM aliases r JOIN namesakes e ON r.name IN (e.a,e.b)
), conflicts AS (
    SELECT x.seed FROM identities i JOIN aliases x ON i.a=x.name
    JOIN aliases y ON i.b=y.name AND x.seed=y.seed WHERE i.pred='not_same_as'
), direct AS (
    SELECT DISTINCT name FROM aliases WHERE seed=name OR seed NOT IN (SELECT seed FROM conflicts)
), adjacent AS (
    SELECT DISTINCT CASE WHEN subject IN (SELECT name FROM direct) THEN object ELSE subject END AS name
    FROM visible WHERE subject IS NOT NULL
      AND body#>>'{relation,predicate}' NOT IN ('same_as','not_same_as','document_link')
      AND names && ARRAY(SELECT name FROM direct)
      AND (subject IN (SELECT name FROM direct) OR object IN (SELECT name FROM direct))
), frontier AS (
    SELECT name,2 AS strength FROM direct
    UNION ALL SELECT name,1 FROM adjacent WHERE name NOT IN (SELECT name FROM direct)
), sources AS (
    SELECT ref FROM seeds WHERE seq IS NULL
    UNION SELECT unnest(evidence) FROM seeds
    EXCEPT SELECT ref FROM psyche_atropos.falls WHERE owner=$1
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
