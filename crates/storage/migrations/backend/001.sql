-- SPDX-License-Identifier: AGPL-3.0-only
-- What the parts of crates/backend keep: schedules, deliveries, messages that
-- wait and approvals. Only that crate reads the bodies. One database can hold
-- several stores.
CREATE TABLE psyche_backend.rows (
    store text NOT NULL,
    -- Read by prefix, in the order of the bytes.
    key text COLLATE "C" NOT NULL,
    version bigint NOT NULL CHECK (version > 0),
    body text NOT NULL,
    PRIMARY KEY (store, key)
);
-- A sample of the bodies would outlive the rows.
ALTER TABLE psyche_backend.rows ALTER COLUMN body SET STATISTICS 0;
