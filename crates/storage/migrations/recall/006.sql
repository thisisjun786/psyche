-- SPDX-License-Identifier: AGPL-3.0-only
-- Preserve exact entity identifiers. The name search columns are case-folded.
CREATE VIEW psyche_recall.relations AS
SELECT owner,ref,seq,known,starts,ends,replaced_at,
       body->>'kind' AS kind,body->>'holder' COLLATE "C" AS holder,
       (body#>>'{relation,subject}') COLLATE "C" AS subj,
       (body#>>'{relation,predicate}') COLLATE "C" AS pred,
       (body#>>'{relation,object}') COLLATE "C" AS obj
FROM psyche_recall.docs WHERE NOT fallen AND subject IS NOT NULL AND object IS NOT NULL;

CREATE INDEX relations_out ON psyche_recall.docs
    (owner, ((body#>>'{relation,subject}') COLLATE "C"))
    WHERE NOT fallen AND subject IS NOT NULL AND object IS NOT NULL;
CREATE INDEX relations_in ON psyche_recall.docs
    (owner, ((body#>>'{relation,object}') COLLATE "C"))
    WHERE NOT fallen AND subject IS NOT NULL AND object IS NOT NULL;
CREATE INDEX relations_fact ON psyche_recall.docs
    (owner, ((body#>>'{relation,predicate}') COLLATE "C"), seq)
    WHERE NOT fallen AND subject IS NOT NULL AND object IS NOT NULL AND body->>'kind'='fact';
