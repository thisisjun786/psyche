-- SPDX-License-Identifier: AGPL-3.0-only
-- The host supplies search indexes on its migrated tables. Reuse only
-- destination definitions and quote their names, including mixed case.
SELECT format('%I.%I',n.nspname,c.relname),
       i.indrelid='psyche_seat.memories'::regclass
       AND c.relname='memory_words' AND a.amname='gin' AS built_in
FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
JOIN pg_namespace n ON n.oid=c.relnamespace
JOIN pg_am a ON a.oid=c.relam
WHERE (i.indrelid='psyche_seat.memories'::regclass
       OR i.indrelid IN (SELECT t::regclass FROM unnest($1::text[]) t))
  AND (a.amname IN ('hnsw','ivfflat') OR EXISTS (
       SELECT FROM pg_opclass op WHERE op.oid=ANY(i.indclass)
         AND op.opcintype='tsvector'::regtype))
