-- SPDX-License-Identifier: AGPL-3.0-only
-- Installing the trigger excludes concurrent source updates through commit.
-- It also covers a writer that opened the previous schema before migration.
CREATE FUNCTION psyche_seat.erase_fallen() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    -- Only the seat creates record:<seq> sources. Look up the primary key
    -- directly, even when the root of the withdrawal is itself a record.
    UPDATE psyche_seat.records SET body = ''
    WHERE seat = NEW.seat AND seq = substr(NEW.id, 8)::bigint AND body <> '';
    RETURN NULL;
END;
$$;

CREATE TRIGGER erase_fallen
AFTER UPDATE OF fallen ON psyche_seat.sources
FOR EACH ROW
WHEN (OLD.fallen IS NULL AND NEW.fallen IS NOT NULL AND NEW.id LIKE 'record:%')
EXECUTE FUNCTION psyche_seat.erase_fallen();

-- No query filters on bodies. Avoid collecting samples of them for planning.
ALTER TABLE psyche_seat.records ALTER COLUMN body SET STATISTICS 0;

UPDATE psyche_seat.records r SET body = ''
FROM psyche_seat.sources s
WHERE s.fallen IS NOT NULL AND s.seat = r.seat AND s.id = 'record:' || r.seq
  AND r.body <> '';
