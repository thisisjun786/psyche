-- SPDX-License-Identifier: AGPL-3.0-only
-- Korean particles attach to the word before them. Names and search words are
-- kept without them, so 프시케가 and 프시케를 find each other. The rules are those
-- of `mind::korean::stem` in `crates/cognition`. Its tests compare the two.
-- Existing rows keep their text and vectors. Only their search keys change.
CREATE FUNCTION psyche_atropos.stem(name text) RETURNS text
LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $$
DECLARE
    rest text;
    sound integer;
BEGIN
    WHILE name ~ '(은|이|을|는|가|를|와|랑|에|엔|서|한테|께|의|과|로|게|까지|부터|처럼|도|만)$'
      AND name !~ '(휴가|평가|참가|허가|증가|추가|사랑|집들이|나들이|놀이|맞이|풀이|고양이|호랑이|어린이|회의|강의|주의)$'
    LOOP
        -- What the syllable before has to end with: a (c)onsonant, a (v)owel, a
        -- vowel or ㄹ (o), anything but a (n)umber, or nothing in particular.
        SELECT shorter INTO rest FROM unnest(
            ARRAY['은','이','을','는','가','를','와','랑','에','엔','에서','한테','께',
                  '의','과','으로','로','에게','에게서','한테서','께서','까지','부터','처럼','도','만'],
            ARRAY['c','c','c','v','v','v','v','v','','','','','',
                  '','c','c','o','','','','','','','','n','n']
        ) AS rules(particle,before)
        CROSS JOIN LATERAL (SELECT left(name,-length(particle)) AS shorter) s
        CROSS JOIN LATERAL (SELECT right(shorter,1) AS last) l
        CROSS JOIN LATERAL (SELECT CASE WHEN ascii(last) BETWEEN 44032 AND 55203
                                        THEN (ascii(last)-44032)%28 END AS final) f
        WHERE right(name,length(particle))=particle
          AND last<>'' AND last !~ '\s'
          AND CASE before WHEN 'c' THEN final IS DISTINCT FROM 0
                          WHEN 'v' THEN coalesce(final,0)=0
                          WHEN 'o' THEN coalesce(final,0) IN (0,8)
                          WHEN 'n' THEN shorter !~ '([0-9]|(^|\s)[0-9수몇일이삼사오육칠팔구십백천만억조]*[십백천][일이삼사오육칠팔구]?)$'
                          ELSE true END
        ORDER BY length(particle) DESC LIMIT 1;
        EXIT WHEN rest IS NULL;
        sound := ascii(right(rest,1));
        -- A stem of one syllable is too short to trust.
        EXIT WHEN sound BETWEEN 44032 AND 55203 AND length(substring(rest FROM '\S+$'))<2;
        name := rest;
    END LOOP;
    RETURN name;
END $$;

-- What a text can be found by: its words, and those with a particle without it.
CREATE FUNCTION psyche_atropos.search_words(body text) RETURNS tsvector
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE SET search_path=pg_catalog AS $$
    SELECT words || array_to_tsvector(ARRAY(
        SELECT DISTINCT cut FROM unnest(tsvector_to_array(words)) word
        CROSS JOIN LATERAL (SELECT psyche_atropos.stem(word) AS cut OFFSET 0) s WHERE cut<>word))
    FROM to_tsvector('simple',body) words
$$;

UPDATE psyche_atropos.docs SET
    names=ARRAY(SELECT DISTINCT psyche_atropos.stem(name) FROM unnest(names) name),
    subject=psyche_atropos.stem(subject), object=psyche_atropos.stem(object),
    words=coalesce(psyche_atropos.search_words(body->>'text'),words)
WHERE NOT fallen AND (body->>'text' ~ '[가-힣]' OR names::text ~ '[가-힣]');
