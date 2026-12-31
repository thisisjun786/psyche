-- SPDX-License-Identifier: AGPL-3.0-only
-- Keep a word-free revision even for empty stretches. The key is disjoint
-- from every {id,revision} document. A fallen row has no live projections.
-- The caller holds the owner lock and rolls back the whole delta on conflict.
WITH incoming(ref, body) AS (
    SELECT jsonb_build_object('journal',key), jsonb_build_object('revision',value)
    FROM jsonb_each($2::jsonb)
), saved AS (
    INSERT INTO psyche_atropos.docs AS d(owner,ref,body,known,names,evidence,parents,words,fallen)
    SELECT $1,ref,body,0,'{}','{}','{}','',true FROM incoming
    ON CONFLICT (owner,ref) DO UPDATE SET body=excluded.body
    WHERE d.body->'revision' < excluded.body->'revision'
)
SELECT EXISTS (
    SELECT FROM incoming i JOIN psyche_atropos.docs d ON d.owner=$1 AND d.ref=i.ref
    WHERE d.body->'revision' > i.body->'revision'
)
