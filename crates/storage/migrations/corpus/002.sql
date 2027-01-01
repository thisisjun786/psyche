-- SPDX-License-Identifier: AGPL-3.0-only
-- An export for training is a set of files. A row of `datasets` says which
-- format they have and holds the count and SHA-256 of each one.
ALTER TABLE psyche_corpus.datasets
    ADD COLUMN format text NOT NULL DEFAULT 'episodes' CHECK (format <> ''),
    ADD COLUMN contents jsonb NOT NULL DEFAULT '{}';

-- An embedding and a ranking are answers of a model as well.
ALTER TABLE psyche_corpus.steps
    DROP CONSTRAINT calls_name_route_and_model,
    ADD CONSTRAINT calls_name_route_and_model
        CHECK (kind NOT IN ('model', 'judgment', 'embedding', 'ranking')
            OR (route IS NOT NULL AND model IS NOT NULL));
