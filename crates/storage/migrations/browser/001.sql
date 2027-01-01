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

-- Direct deletion by ID, time range or SQL releases the matching holder.
-- /forget has already marked its links withdrawn and needs them for the
-- journal sweep, including after an interrupted file removal.
CREATE FUNCTION psyche_browser.release_picture() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    WITH gone AS (
        DELETE FROM psyche_browser.links
        WHERE (product, person, id, arrived) = (OLD.product, OLD.person, OLD.id, OLD.arrived)
          AND NOT withdrawn
        RETURNING owner, arrived
    )
    DELETE FROM psyche_files.objects f USING gone g
    WHERE f.kind = 'browser' AND f.owner = g.owner AND f.holder = g.arrived::text;
    RETURN NULL;
END
$$;

CREATE TRIGGER release_browser_picture AFTER DELETE ON psyche_capture.originals
FOR EACH ROW EXECUTE FUNCTION psyche_browser.release_picture();
