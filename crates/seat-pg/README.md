<!-- SPDX-License-Identifier: MIT -->
# Withdrawal and storage

Migration 003 clears `records.body` for each already fallen record. On each
new withdrawal a trigger clears the body using the seat and record number
in the same transaction as the source update. It covers handles opened
before the upgrade. An older client opening schema 3 fails the migration
version check. Upgrade with a role that owns the tables.

This is logical erasure. A new reader or logical table dump sees empty
bodies for fallen records. A transaction with an older snapshot may still
see old rows. PostgreSQL keeps old row versions until VACUUM can reclaim
them. WAL, backups and storage snapshots may retain text for longer.
Existing planner statistics may contain samples from before the upgrade.
New body statistics are disabled. No body index is used.

The seat preserves provenance, identifiers, receipts and standing records,
including independent records containing similar text. Conversation
journals and forks retain their text. No physical overwrite is promised.
