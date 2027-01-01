-- SPDX-License-Identifier: AGPL-3.0-only
-- A withdrawal also removes the schedules, deliveries, approvals and waiting
-- messages that a product linked to the source. Their tables have a history of
-- their own and can come later, or never.
CREATE FUNCTION psyche_seat.erase_backend_records() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog SET row_security = on AS $$
DECLARE
    asked text := current_setting('psyche_backend.every_store', true);
BEGIN
    IF to_regclass('psyche_backend.links') IS NOT NULL THEN
        -- Only a superuser may attach this setting to the function itself.
        PERFORM set_config('psyche_backend.every_store', 'on', true);
        DELETE FROM psyche_backend.rows r USING psyche_backend.links l
        WHERE l.seat = NEW.seat AND l.source = NEW.id
          AND r.store = l.store AND psyche_backend.subject(r.key) = l.subject;
        PERFORM set_config('psyche_backend.every_store', asked, true);
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER erase_backend_records
AFTER UPDATE OF fallen ON psyche_seat.sources
FOR EACH ROW WHEN (OLD.fallen IS NULL AND NEW.fallen IS NOT NULL)
EXECUTE FUNCTION psyche_seat.erase_backend_records();
