-- SPDX-License-Identifier: AGPL-3.0-only
-- Run only on the small disposable cluster. Each main fork fits in one file.
-- Pass removed and control as psql variables. A byte match is not a live row.
VACUUM;
CHECKPOINT;
WITH heaps AS (
    SELECT oid,reltoastrelid FROM pg_catalog.pg_class
    WHERE relnamespace='psyche_atropos'::regnamespace AND relkind='r'
), storage AS (
    SELECT oid FROM heaps UNION SELECT reltoastrelid FROM heaps WHERE reltoastrelid<>0
), files AS (
    SELECT oid FROM storage
    UNION SELECT indexrelid FROM pg_catalog.pg_index JOIN storage ON indrelid=storage.oid
), bytes AS MATERIALIZED (
    SELECT oid::regclass AS relation,pg_relation_filepath(oid) AS path,
           pg_relation_size(oid) AS size,pg_read_binary_file(pg_relation_filepath(oid)) AS data
    FROM files
)
SELECT relation,path,size,octet_length(data)=size AS complete,
       position(convert_to(:'removed','UTF8') IN data) AS removed_offset,
       position(convert_to(:'control','UTF8') IN data) AS control_offset
FROM bytes ORDER BY relation::text;
