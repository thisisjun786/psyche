-- SPDX-License-Identifier: AGPL-3.0-only
-- PostgreSQL refuses a `tsvector` over 1 MiB and an index entry over about 2,700
-- bytes. One such row stopped the whole view for good, so only the start of a very
-- long text and of a very long name can be found. The document itself stays whole.

-- What a name is looked up by. A name that the engine writes has at most 128 letters.
-- The start of a name, cut the same way, has the same key as the whole.
CREATE FUNCTION psyche_atropos.name_key(name text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path=pg_catalog AS $$
    SELECT psyche_atropos.stem(lower(trim(left(trim(name),128))))
$$;

-- As in 016, for the first 128 KiB of a text. A word with hyphens is kept whole and
-- in parts, and each of these again without its particle. Even then it all fits.
CREATE OR REPLACE FUNCTION psyche_atropos.search_words(body text) RETURNS tsvector
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path=pg_catalog AS $$
    SELECT words || array_to_tsvector(ARRAY(
        SELECT DISTINCT cut FROM unnest(tsvector_to_array(words)) word
        CROSS JOIN LATERAL (SELECT psyche_atropos.stem(word) AS cut OFFSET 0) s WHERE cut<>word))
    FROM (SELECT max(letters) AS most FROM unnest(ARRAY[131072,65536,43690,32768]) letters
          WHERE octet_length(left(body,letters))<=131072) fits
    CROSS JOIN LATERAL to_tsvector('simple',left(body,most)) words
$$;

-- Words that were stored already fit. A long name that did only because it compresses
-- well gets the key that it is looked up by from now on. Its end is cut before a
-- particle is, so take it from the document as 017 does.
UPDATE psyche_atropos.docs SET
    names=ARRAY(SELECT DISTINCT psyche_atropos.name_key(name) FROM (
        SELECT jsonb_array_elements_text(body->'about') AS name
        UNION ALL SELECT rel->>'subject'
        UNION ALL SELECT rel->>'object'
    ) a WHERE trim(name)<>''),
    subject=psyche_atropos.name_key(rel->>'subject'),
    object=psyche_atropos.name_key(rel->>'object')
FROM (SELECT owner AS o, ref AS r, CASE WHEN body#>>'{replaces,why}' IS DISTINCT FROM 'ended'
                                       THEN body->'relation' END AS rel
      FROM psyche_atropos.docs
      WHERE NOT fallen AND seq IS NOT NULL) kept
WHERE owner=o AND ref=r AND EXISTS(
    SELECT FROM (
        SELECT jsonb_array_elements_text(body->'about') AS name
        UNION ALL SELECT rel->>'subject'
        UNION ALL SELECT rel->>'object'
    ) a WHERE length(trim(name))>128);
