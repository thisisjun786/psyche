-- SPDX-License-Identifier: AGPL-3.0-only
-- Who may use which store, and which source a record was made from.

-- The owner of the tables grants a store to a login, which needs no right to
-- change a schema. A setting can narrow a grant and never make one.
CREATE TABLE psyche_backend.access (
    principal oid NOT NULL,
    store text NOT NULL,
    PRIMARY KEY (principal, store)
);

CREATE FUNCTION psyche_backend.owns(actor name) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT pg_has_role(actor, c.relowner, 'USAGE')
    FROM pg_class c WHERE c.oid = 'psyche_backend.rows'::regclass
$$;

-- The store this transaction named, if `actor` may use it. The policies pass
-- CURRENT_USER, because in here that is the owner.
CREATE FUNCTION psyche_backend.current_store(actor name) RETURNS text
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT wanted
    FROM (SELECT nullif(current_setting('psyche_backend.store', true), '')) AS s(wanted)
    WHERE psyche_backend.owns(actor)
       OR EXISTS (SELECT FROM psyche_backend.access a JOIN pg_roles r ON r.oid = a.principal
                  WHERE a.store = wanted AND pg_has_role(actor, r.oid, 'USAGE'))
$$;

-- A backup and a withdrawal reach every store. Only the owner can ask for that.
CREATE FUNCTION psyche_backend.every_store(actor name) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT coalesce(current_setting('psyche_backend.every_store', true), '') = 'on'
       AND psyche_backend.owns(actor)
$$;

-- What a record is about: the same for every row of one schedule, delivery,
-- approval or waiting message. NULL for a row that holds no words, such as the
-- cursor of a messenger or the ID of a message that was seen.
CREATE FUNCTION psyche_backend.subject(key text) RETURNS text
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog AS $$
    SELECT CASE
        WHEN key ~ '^(delivery|approval)/[a-z]+/' THEN regexp_replace(key, '^([a-z]+)/[a-z]+/', '\1/')
        WHEN key LIKE 'clock/schedule/%' THEN 'clock/' || substr(key, 16)
        WHEN key LIKE 'clock/fire/%' THEN 'clock/' || regexp_replace(substr(key, 12), '@[0-9]+$', '')
        WHEN key LIKE 'channel/waiting/%' THEN 'channel/' || substr(key, 17)
    END
$$;
CREATE INDEX by_subject ON psyche_backend.rows (store, psyche_backend.subject(key))
    WHERE psyche_backend.subject(key) IS NOT NULL;

-- The source of a subject. It can be there before the first row is, and it stays
-- after a withdrawal, so that nothing brings the subject back.
CREATE TABLE psyche_backend.links (
    store text NOT NULL,
    subject text NOT NULL,
    seat bigint NOT NULL,
    source text NOT NULL,
    PRIMARY KEY (store, subject, seat, source)
);
CREATE INDEX by_source ON psyche_backend.links (seat, source);

-- Stores that came out of a backup. What they still had to do may have been done
-- since, so the next opening settles that first.
CREATE TABLE psyche_backend.restored (store text PRIMARY KEY);

-- An unset setting matches no row, also on a reused connection.
ALTER TABLE psyche_backend.rows ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_backend.rows FORCE ROW LEVEL SECURITY;
CREATE POLICY one_store ON psyche_backend.rows USING (
    store = (SELECT psyche_backend.current_store(CURRENT_USER))
    OR (SELECT psyche_backend.every_store(CURRENT_USER))
);
ALTER TABLE psyche_backend.links ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_backend.links FORCE ROW LEVEL SECURITY;
CREATE POLICY one_store ON psyche_backend.links USING (
    store = (SELECT psyche_backend.current_store(CURRENT_USER))
    OR (SELECT psyche_backend.every_store(CURRENT_USER))
);
ALTER TABLE psyche_backend.restored ENABLE ROW LEVEL SECURITY;
ALTER TABLE psyche_backend.restored FORCE ROW LEVEL SECURITY;
CREATE POLICY one_store ON psyche_backend.restored USING (
    store = (SELECT psyche_backend.current_store(CURRENT_USER))
    OR (SELECT psyche_backend.every_store(CURRENT_USER))
);

-- The lock makes a withdrawal wait for this transaction and then see its rows.
-- A writer that had to wait for the withdrawal finds the source gone. The seat's
-- tables are needed only once there is a link.
CREATE FUNCTION psyche_backend.require_source() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
BEGIN
    PERFORM FROM psyche_seat.sources
        WHERE seat = NEW.seat AND id = NEW.source AND fallen IS NULL FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'unavailable source of a record' USING ERRCODE = 'PSB01';
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER require_source AFTER INSERT ON psyche_backend.links
FOR EACH ROW EXECUTE FUNCTION psyche_backend.require_source();

CREATE FUNCTION psyche_backend.require_sources() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog SET row_security = on AS $$
DECLARE
    l record;
    asked text := current_setting('psyche_backend.every_store', true);
BEGIN
    -- Only a superuser may attach this setting to the function itself.
    PERFORM set_config('psyche_backend.every_store', 'on', true);
    FOR l IN SELECT seat, source FROM psyche_backend.links
             WHERE store = NEW.store AND subject = psyche_backend.subject(NEW.key)
             ORDER BY seat, source LOOP
        PERFORM FROM psyche_seat.sources
            WHERE seat = l.seat AND id = l.source AND fallen IS NULL FOR SHARE;
        IF NOT FOUND THEN
            RAISE EXCEPTION 'unavailable source of a record' USING ERRCODE = 'PSB01';
        END IF;
    END LOOP;
    PERFORM set_config('psyche_backend.every_store', asked, true);
    RETURN NULL;
END
$$;
-- An update needs no look: a withdrawal removes the row that it would change.
CREATE TRIGGER require_sources AFTER INSERT ON psyche_backend.rows
FOR EACH ROW EXECUTE FUNCTION psyche_backend.require_sources();
