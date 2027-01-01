-- SPDX-License-Identifier: AGPL-3.0-only
-- Each owner keeps one embedding width instead of the whole database. Without a
-- width of its own, an owner with vectors has the one in `config`, which no
-- longer changes once an owner relies on it.
ALTER TABLE psyche_atropos.docs DROP CONSTRAINT docs_dims_fkey;
ALTER TABLE psyche_atropos.marks ADD COLUMN embedding_dims integer
    CHECK (embedding_dims BETWEEN 1 AND 16000);
