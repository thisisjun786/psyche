-- SPDX-License-Identifier: AGPL-3.0-only
-- Only application journals have a binding. Named seats remain independent.
CREATE TABLE psyche_seat.journals (
    seat bigint PRIMARY KEY REFERENCES psyche_seat.seats,
    token uuid NOT NULL DEFAULT gen_random_uuid()
);
