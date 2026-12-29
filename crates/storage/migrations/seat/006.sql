-- SPDX-License-Identifier: AGPL-3.0-only
-- Installation metadata. Restore targets install the same migrations from
-- the products and get fresh local grants from the host.
CREATE SCHEMA psyche_product;
CREATE TABLE psyche_product.history (
    namespace text NOT NULL, product text NOT NULL, version bigint NOT NULL,
    checksum text NOT NULL, created_table text,
    PRIMARY KEY (namespace, version), UNIQUE (namespace, created_table)
);
CREATE TABLE psyche_product.access (
    principal oid PRIMARY KEY, product text NOT NULL, seat_name text NOT NULL
);

-- A session setting can narrow a grant, never create one. The policy passes
-- CURRENT_USER before entering this function's protected lookup.
CREATE FUNCTION psyche_product.visible(actor name, journal bigint, owner_id text)
RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT journal::text = current_setting('app.seat_id', true)
       AND EXISTS (SELECT FROM psyche_product.access a
                   JOIN pg_catalog.pg_roles r ON r.oid = a.principal
                   JOIN psyche_seat.seats s ON s.name = a.seat_name
                   WHERE r.rolname = actor AND s.id = journal AND a.product = owner_id)
$$;

CREATE FUNCTION psyche_product.check_source() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF (OLD.seat, OLD.source) IS DISTINCT FROM (NEW.seat, NEW.source) THEN
            RAISE EXCEPTION 'immutable product provenance';
        END IF;
        -- Withdrawal already waits for this row. Never wait back on its source.
        RETURN NULL;
    END IF;
    -- Serialize an insert with withdrawal, including withdrawal of a parent.
    PERFORM FROM psyche_seat.sources
        WHERE seat = NEW.seat AND id = NEW.source AND fallen IS NULL FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'unavailable product source';
    END IF;
    RETURN NULL;
END
$$;

CREATE FUNCTION psyche_product.erase_source() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    t record;
BEGIN
    FOR t IN SELECT namespace, created_table FROM psyche_product.history
             WHERE created_table IS NOT NULL LOOP
        EXECUTE format('DELETE FROM %I.%I WHERE seat = $1 AND source = $2',
                       t.namespace, t.created_table) USING NEW.seat, NEW.id;
    END LOOP;
    RETURN NULL;
END
$$;

-- Recovery defers this hook while computing the expected survivor checksums.
CREATE CONSTRAINT TRIGGER erase_product_source
AFTER UPDATE OF fallen ON psyche_seat.sources DEFERRABLE INITIALLY IMMEDIATE
FOR EACH ROW WHEN (OLD.fallen IS NULL AND NEW.fallen IS NOT NULL)
EXECUTE FUNCTION psyche_product.erase_source();
