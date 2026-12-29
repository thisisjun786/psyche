-- SPDX-License-Identifier: AGPL-3.0-only
-- Read the current document so later propagation also moves existing relations.
CREATE OR REPLACE VIEW psyche_recall.relations AS
SELECT owner,ref,seq,known,starts,ends,replaced_at,
       body->>'kind' AS kind,body->>'holder' COLLATE "C" AS holder,
       (body#>>'{relation,subject}') COLLATE "C" AS subj,
       (body#>>'{relation,predicate}') COLLATE "C" AS pred,
       (body#>>'{relation,object}') COLLATE "C" AS obj,
       coalesce((body->>'fiction')::boolean,false) AS fiction
FROM psyche_recall.docs WHERE NOT fallen AND subject IS NOT NULL AND object IS NOT NULL;
