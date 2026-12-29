-- SPDX-License-Identifier: AGPL-3.0-only
-- Seal the ordered history, trigger events, conditions and function bodies.
-- Local role grants come from the destination host, never the archive.
SELECT json_build_array(
    (SELECT json_agg(ARRAY[product,version::text,checksum,created_table] ORDER BY version)
     FROM psyche_product.history WHERE namespace=$1),
    pg_get_triggerdef(bridge.oid), pg_get_functiondef(bridge.tgfoid),
    pg_get_triggerdef(erase.oid), pg_get_functiondef(erase.tgfoid),
    pg_get_functiondef('psyche_product.visible(name,bigint,text)'::regprocedure)
)::text
FROM psyche_product.history h
JOIN pg_namespace n ON n.nspname=h.namespace
JOIN pg_class c ON c.relnamespace=n.oid AND c.relname=h.created_table
JOIN pg_policy p ON p.polrelid=c.oid
JOIN pg_trigger bridge ON bridge.tgrelid=c.oid AND bridge.tgname='product_source'
JOIN pg_trigger erase ON erase.tgrelid='psyche_seat.sources'::regclass AND erase.tgname='erase_product_source'
WHERE h.namespace=$1 AND h.created_table=$2
  AND c.relkind='r' AND c.relrowsecurity
  AND p.polname='product_scope' AND p.polcmd='*' AND p.polwithcheck IS NULL
  AND p.polpermissive AND p.polroles='{0}'
  AND pg_get_expr(p.polqual,p.polrelid) =
      format('psyche_product.visible(CURRENT_USER, seat, %L::text)',h.product)
  AND NOT EXISTS (SELECT FROM pg_policy other WHERE other.polrelid=c.oid AND other.oid<>p.oid)
  AND bridge.tgenabled='O' AND bridge.tgfoid='psyche_product.check_source()'::regprocedure
  AND erase.tgenabled='O' AND erase.tgfoid='psyche_product.erase_source()'::regprocedure
