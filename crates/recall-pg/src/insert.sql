-- SPDX-License-Identifier: AGPL-3.0-only
INSERT INTO psyche_atropos.docs
    (owner,ref,seq,body,known,starts,ends,uttered,names,evidence,parents,replaces,
     subject,object,words,embedding)
SELECT $1, r, n, b, coalesce((b->>'learned_at')::bigint,(b->>'at')::bigint),
    (b#>>'{held,from}')::bigint, (b#>>'{held,to}')::bigint,
    coalesce((b->>'said_at')::bigint,(b->>'at')::bigint),
    ARRAY(SELECT DISTINCT psyche_atropos.stem(lower(trim(name))) FROM (
        SELECT jsonb_array_elements_text(b->'about') AS name
        UNION ALL SELECT rel->>'subject'
        UNION ALL SELECT rel->>'object'
    ) a WHERE trim(name)<>''),
    ARRAY(SELECT DISTINCT q->'line' FROM jsonb_array_elements(b->'evidence') q),
    ARRAY(SELECT jsonb_array_elements(b->'derived_from')), b#>'{replaces,claim}',
    psyche_atropos.stem(lower(trim(rel->>'subject'))),psyche_atropos.stem(lower(trim(rel->>'object'))),
    psyche_atropos.search_words(b->>'text'),
    CASE WHEN pos>0 THEN ($3::real[])[pos:pos+$4::integer-1]::@vector@.vector END
FROM jsonb_to_recordset($2) AS rows(r jsonb, n bigint, b jsonb, pos integer)
CROSS JOIN LATERAL (SELECT CASE WHEN b#>>'{replaces,why}' IS DISTINCT FROM 'ended'
                               THEN b->'relation' END AS rel) data
ON CONFLICT (owner,ref) DO NOTHING
