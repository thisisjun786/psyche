-- SPDX-License-Identifier: AGPL-3.0-only
, complete AS MATERIALIZED (
    SELECT seq,ref,1::real AS score FROM visible
    WHERE words @@ plainto_tsquery('simple',$8)
    ORDER BY seq,ref LIMIT $7
), terms AS (
    SELECT unnest(tsvector_to_array(to_tsvector('simple',$8))) AS term
), matches AS (
    SELECT seq,ref,term,1/sqrt(count(*) OVER(PARTITION BY term)) AS weight
    FROM terms JOIN visible ON words @@ quote_literal(term)::tsquery
    WHERE (SELECT count(*) FROM complete)<$7
), partial AS (
    SELECT seq,ref,(sum(weight)/(SELECT sum(weight) FROM
        (SELECT DISTINCT term,weight FROM matches) weights))::real AS score
    FROM matches GROUP BY seq,ref
)
SELECT * FROM complete WHERE (SELECT count(*) FROM complete)=$7
UNION ALL SELECT * FROM partial
ORDER BY score DESC,seq,ref LIMIT $7
