-- SPDX-License-Identifier: AGPL-3.0-only
-- A second vector per document, of a model that runs on this computer. Search
-- uses it only while the model behind `docs.embedding` gives no answer. Model,
-- width and gaps are separate, so neither index ever waits for or replaces the
-- other. Existing rows start as gaps and keep everything they have.
CREATE TABLE psyche_atropos.shadow_vectors (
    owner text,
    ref jsonb,
    embedding @shadow@ NOT NULL,
    PRIMARY KEY (owner,ref),
    FOREIGN KEY (owner,ref) REFERENCES psyche_atropos.docs ON DELETE CASCADE
);
ALTER TABLE psyche_atropos.marks ADD COLUMN shadow_model text;
ALTER TABLE psyche_atropos.docs ADD COLUMN shadowed boolean NOT NULL DEFAULT false;
CREATE INDEX missing_shadows ON psyche_atropos.docs(owner,ref)
    WHERE NOT fallen AND NOT shadowed;

-- Every withdrawal and retirement sets `fallen`. The vector goes in the same
-- statement, so no failure can leave a withdrawn memory in the shadow.
CREATE OR REPLACE FUNCTION psyche_atropos.erase_doc() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    DELETE FROM psyche_atropos.shadow_vectors WHERE owner=NEW.owner AND ref=NEW.ref;
    NEW.shadowed := false;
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
