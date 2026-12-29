-- SPDX-License-Identifier: MIT
ALTER TABLE psyche_recall.marks ADD COLUMN embedding_model text;
CREATE INDEX missing_vectors ON psyche_recall.docs(owner, ref)
    WHERE NOT fallen AND embedding IS NULL;
