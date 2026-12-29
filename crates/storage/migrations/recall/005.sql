-- SPDX-License-Identifier: AGPL-3.0-only
CREATE INDEX dependencies_by_child ON psyche_recall.dependencies(owner,child);
CREATE INDEX withdrawn_ids ON psyche_recall.falls(owner,(ref->>'id'));
CREATE INDEX original_ids ON psyche_recall.docs(owner,(ref->>'id')) WHERE seq IS NULL;
CREATE INDEX cited_ids ON psyche_recall.dependencies(owner,(source->>'id')) WHERE NOT required;

-- Preserve owner, identity, sequence, parent references and the fallen flag.
-- The existing sync_doc trigger removes the live projections after the update.
CREATE FUNCTION psyche_recall.erase_doc() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    NEW.body := '{}';
    NEW.known := 0;
    NEW.starts := NULL;
    NEW.ends := NULL;
    NEW.uttered := NULL;
    NEW.names := '{}';
    NEW.evidence := '{}';
    NEW.replaces := NULL;
    NEW.subject := NULL;
    NEW.object := NULL;
    NEW.replaced_by := NULL;
    NEW.replaced_at := NULL;
    NEW.closed_at := NULL;
    NEW.undecided := '{}';
    NEW.repeats := '{}';
    NEW.words := '';
    NEW.embedding := NULL;
    RETURN NEW;
END $$;
CREATE TRIGGER erase_doc BEFORE UPDATE OF fallen ON psyche_recall.docs
FOR EACH ROW WHEN (NEW.fallen) EXECUTE FUNCTION psyche_recall.erase_doc();

-- Verdicts are needed until their surviving endpoints have been recomputed.
CREATE FUNCTION psyche_recall.erase_verdicts(who text, touched jsonb[]) RETURNS void
LANGUAGE sql SET search_path=pg_catalog AS $$
    WITH removed AS (
        DELETE FROM psyche_recall.verdicts v
        WHERE (who IS NULL OR (v.owner=who AND
              (v.ref=ANY(touched) OR v.earlier=ANY(touched) OR v.later=ANY(touched))))
          AND EXISTS (SELECT FROM psyche_recall.falls f
                      WHERE f.owner=v.owner AND f.ref IN (v.ref,v.earlier,v.later))
        RETURNING owner,ref
    )
    INSERT INTO psyche_recall.falls SELECT owner,ref FROM removed ON CONFLICT DO NOTHING
$$;

INSERT INTO psyche_recall.falls SELECT owner,ref FROM psyche_recall.docs WHERE fallen
ON CONFLICT DO NOTHING;
UPDATE psyche_recall.docs SET fallen=true WHERE fallen;
DELETE FROM psyche_recall.dependencies d USING psyche_recall.falls f
WHERE d.owner=f.owner AND d.child=f.ref;
SELECT psyche_recall.erase_verdicts(NULL,NULL);
