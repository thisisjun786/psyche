-- SPDX-License-Identifier: AGPL-3.0-only
-- Optional owner-only catalog. The product grants no direct agent access.
CREATE SCHEMA IF NOT EXISTS psyche_forge;
CREATE TABLE IF NOT EXISTS psyche_forge.repositories (
    name text PRIMARY KEY,
    generation uuid UNIQUE NOT NULL,
    refs text NOT NULL
);
CREATE TABLE IF NOT EXISTS psyche_forge.issues (
    id uuid PRIMARY KEY,
    repository text NOT NULL REFERENCES psyche_forge.repositories,
    card text NOT NULL,
    closed boolean NOT NULL DEFAULT false
);
CREATE TABLE IF NOT EXISTS psyche_forge.reviews (
    issue uuid NOT NULL REFERENCES psyche_forge.issues,
    base text NOT NULL,
    head text NOT NULL,
    visible_base text NOT NULL,
    visible_head text NOT NULL,
    PRIMARY KEY (issue, base, head)
);
