-- SPDX-License-Identifier: AGPL-3.0-only
-- Empty until Mnemosyne enrolls this database for recovery.
CREATE TABLE psyche_seat.recovery (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    ledger uuid NOT NULL
);
