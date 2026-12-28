-- SPDX-License-Identifier: MIT
-- Empty until Mnemosyne enrolls this database for recovery.
CREATE TABLE psyche_seat.recovery (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    ledger uuid NOT NULL
);
