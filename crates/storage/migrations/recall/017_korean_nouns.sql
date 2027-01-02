-- SPDX-License-Identifier: AGPL-3.0-only
-- Nouns that end like a word with a particle keep their end: 고속도로 is not 고속
-- and 강원도 is not 강원. The rules are those of `mind::korean::stem` in
-- `crates/cognition`. Its tests compare the two.
CREATE OR REPLACE FUNCTION psyche_atropos.stem(name text) RETURNS text
LANGUAGE plpgsql IMMUTABLE STRICT PARALLEL SAFE AS $$
DECLARE
    rest text;
    sound integer;
BEGIN
    WHILE name ~ '(은|이|을|는|가|를|와|랑|에|엔|서|한테|께|의|과|로|게|까지|부터|처럼|도|만)$'
      AND name !~ '(휴가|평가|참가|허가|증가|추가|사랑|집들이|나들이|놀이|맞이|풀이|고양이|호랑이|어린이|회의|강의|주의|고속도로|전용도로|순환도로|간선도로|우회도로|지하도로|해안도로|일반도로|유료도로|자전거도로|활주로|교차로|을지로|해상도|만족도|선호도|난이도|정확도|신뢰도|중요도|완성도|인지도|충성도|숙련도|민감도|투명도|친밀도|유사도|복잡도|심각도|강원도|경기도|충청도|충청북도|충청남도|전라도|전라북도|전라남도|경상도|경상북도|경상남도|황해도|평안도|함경도|울릉도|거제도|강화도|여의도|영종도|백령도|안면도|연평도|전문가|평론가|음악가|소설가|사업가|정치가|예술가|작곡가|건축가|번역가)$'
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

-- A shortened name cannot be made whole again, so take it from the document as
-- `insert.sql` in `crates/recall-pg` does. Only search keys of documents with such a
-- noun change. Their text and vectors stay.
UPDATE psyche_atropos.docs SET
    names=ARRAY(SELECT DISTINCT psyche_atropos.stem(lower(trim(name))) FROM (
        SELECT jsonb_array_elements_text(body->'about') AS name
        UNION ALL SELECT rel->>'subject'
        UNION ALL SELECT rel->>'object'
    ) a WHERE trim(name)<>''),
    subject=psyche_atropos.stem(lower(trim(rel->>'subject'))),
    object=psyche_atropos.stem(lower(trim(rel->>'object'))),
    words=coalesce(psyche_atropos.search_words(body->>'text'),words)
FROM (SELECT owner AS o, ref AS r, CASE WHEN body#>>'{replaces,why}' IS DISTINCT FROM 'ended'
                                       THEN body->'relation' END AS rel
      FROM psyche_atropos.docs
      WHERE NOT fallen AND body::text ~ '(고속도로|전용도로|순환도로|간선도로|우회도로|지하도로|해안도로|일반도로|유료도로|자전거도로|활주로|교차로|을지로|해상도|만족도|선호도|난이도|정확도|신뢰도|중요도|완성도|인지도|충성도|숙련도|민감도|투명도|친밀도|유사도|복잡도|심각도|강원도|경기도|충청도|충청북도|충청남도|전라도|전라북도|전라남도|경상도|경상북도|경상남도|황해도|평안도|함경도|울릉도|거제도|강화도|여의도|영종도|백령도|안면도|연평도|전문가|평론가|음악가|소설가|사업가|정치가|예술가|작곡가|건축가|번역가)') kept
WHERE owner=o AND ref=r;
