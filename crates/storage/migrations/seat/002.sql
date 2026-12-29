-- SPDX-License-Identifier: AGPL-3.0-only
-- The four fixed-width equality keys leave the cursor ordered within a
-- stream. Queries still check the full engine and owner for hash collisions.
CREATE INDEX record_stream ON psyche_seat.records
    (seat, hashtext(engine), hashtext(owner[1]), hashtext(owner[2]), hashtext(owner[3]), seq);
CREATE INDEX completion_stream ON psyche_seat.completions
    (seat, hashtext(engine), hashtext(owner[1]), hashtext(owner[2]), hashtext(owner[3]), cursor);
