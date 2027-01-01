-- SPDX-License-Identifier: AGPL-3.0-only
-- The order in which versions arrived, so that a reader goes on where it stopped.
-- A writer takes the turn of its person first, and nobody reads past a number
-- that is still on its way.
ALTER TABLE psyche_ingest.versions ADD COLUMN arrived bigint GENERATED ALWAYS AS IDENTITY;
CREATE UNIQUE INDEX by_arrival ON psyche_ingest.versions (arrived);
