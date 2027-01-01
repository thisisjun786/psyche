-- SPDX-License-Identifier: AGPL-3.0-only
-- Written only by the browser together with its original. The arrival distinguishes
-- an original from a later recorder entry reusing its id after manual deletion.
CREATE TABLE psyche_browser.links (
    journal text NOT NULL,
    owner text NOT NULL,
    sources text[] NOT NULL,
    product text COLLATE "C" NOT NULL,
    person text COLLATE "C" NOT NULL,
    id text COLLATE "C" NOT NULL,
    arrived bigint NOT NULL,
    pictures text[] NOT NULL,
    withdrawn boolean NOT NULL DEFAULT false,
    PRIMARY KEY (product, person, id, arrived)
);
CREATE INDEX by_journal ON psyche_browser.links (journal, owner);
CREATE INDEX by_source ON psyche_browser.links USING gin (sources);
