-- SPDX-License-Identifier: AGPL-3.0-only
-- Who holds which object of the large-file store. The bytes are in the store
-- under their sha256, once however many rows name them.
CREATE TABLE psyche_files.objects (
    bucket text NOT NULL CHECK (bucket IN ('files', 'brain')),
    sha256 text COLLATE "C" NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    size bigint NOT NULL CHECK (size BETWEEN 0 AND 5368709120),
    -- What holds the object, for whom, and which one of them.
    kind text NOT NULL,
    owner text COLLATE "C" NOT NULL CHECK (octet_length(owner) <= 512),
    holder text COLLATE "C" NOT NULL CHECK (octet_length(holder) <= 512),
    mime text NOT NULL,
    name text NOT NULL,
    added timestamptz NOT NULL DEFAULT now(),
    -- When the holder let go. The object stays for a while after that, and a
    -- holder that comes back finds it.
    released timestamptz,
    PRIMARY KEY (sha256, bucket, kind, owner, holder)
);
CREATE INDEX by_holder ON psyche_files.objects (owner, kind, holder);
