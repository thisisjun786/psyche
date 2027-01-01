-- SPDX-License-Identifier: AGPL-3.0-only
-- The order in which originals arrived, so that a reader goes on where it stopped.
-- A writer takes the turn of its person first, and nobody reads past a number
-- that is still on its way.
ALTER TABLE psyche_capture.originals ADD COLUMN arrived bigint GENERATED ALWAYS AS IDENTITY;
CREATE INDEX by_arrival ON psyche_capture.originals (product, person, arrived);

-- How far the recorder of a device has read, in its own words. It moves together
-- with what it brought.
CREATE TABLE psyche_capture.recorders (
    product text COLLATE "C" NOT NULL,
    person text COLLATE "C" NOT NULL,
    device text COLLATE "C" NOT NULL,
    cursor text,
    PRIMARY KEY (product, person, device)
);
