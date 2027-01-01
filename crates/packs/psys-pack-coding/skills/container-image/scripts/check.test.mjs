import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const NOW = '1797292800'; // 2026-12-15T00:00:00Z
const BASE = `sha256:${'a'.repeat(64)}`;

function run(t, dockerfile, ...args) {
  const dir = mkdtempSync(join(tmpdir(), 'container-image-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, 'Dockerfile');
  writeFileSync(file, dockerfile);
  const out = spawnSync(process.execPath, [join(here, 'check.mjs'), file, '--now', NOW, ...args], { encoding: 'utf8' });
  return { status: out.status, lines: out.stdout.trim().split('\n').filter(Boolean), stderr: out.stderr };
}

const thin = (extra = '') => `FROM slot-build@${BASE}
LABEL psyche.image.role=task \\
      psyche.owner=thumbs \\
      psyche.image.expires=2026-12-22 \\
      psyche.base.digest=${BASE} \\
      psyche.source="tools/thumbs/Dockerfile@4f2c1e0"
${extra}USER root
RUN apt-get update && apt-get install -y --no-install-recommends libvips-tools && rm -rf /var/lib/apt/lists/*
`;

test('a thin task layer on the pinned base with the five labels and a goal-issue tag passes', t => {
  const out = run(t, thin(), '--tag', 'thumbs-42:vips');
  assert.equal(out.status, 0, out.lines.join('\n'));
  assert.deepEqual(out.lines, ['ok: the task image contract holds']);
});

test('labels may come from docker build --label instead of the Dockerfile', t => {
  const out = run(t, `FROM slot-build@${BASE}\nRUN true\n`, '--tag', 'thumbs-42:vips',
    '--label', 'psyche.image.role=task', '--label', 'psyche.owner=thumbs', '--label', 'psyche.image.expires=1797897600',
    '--label', `psyche.base.digest=${BASE}`, '--label', 'psyche.source=tools/thumbs/Dockerfile');
  assert.equal(out.status, 0, out.lines.join('\n'));
});

test('a full image from a distribution tagged latest, with a baked token and a volume, fails on each rule', t => {
  const out = run(t, `FROM ubuntu:latest
ARG DEPLOY_TOKEN
ENV DEPLOY_TOKEN=\${DEPLOY_TOKEN}
COPY .env /app/.env
COPY keys/id_ed25519 /root/.ssh/id_ed25519
VOLUME /cache
LABEL psyche.image.role=task psyche.owner=nightly psyche.source=tools/publisher/Dockerfile
`, '--tag', 'publisher:latest');
  assert.equal(out.status, 1);
  const text = out.lines.join('\n');
  for (const rule of [':latest', 'is not pinned', 'ARG DEPLOY_TOKEN', 'ENV DEPLOY_TOKEN', 'COPY .env', 'COPY keys/id_ed25519',
    'VOLUME /cache', 'psyche.image.expires is missing', 'psyche.base.digest must be', 'is not <goal>-<issue>:<short-tag>']) {
    assert.match(text, new RegExp(rule.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')), `missing problem: ${rule}`);
  }
});

test('the run labels the node sets are refused on a task layer', t => {
  const out = run(t, thin('LABEL psyche.run=r1 psyche.node=n1\n'), '--tag', 'thumbs-42:vips', '--label', 'psyche.expires=1797897600');
  assert.equal(out.status, 1);
  assert.equal(out.lines.filter(l => /set by the node/.test(l)).length, 3);
});

test('an expiry that passed, a digest label that differs from FROM, and a latest tag fail', t => {
  const out = run(t, thin().replace('2026-12-22', '2026-12-01').replace(`psyche.base.digest=${BASE}`, `psyche.base.digest=sha256:${'b'.repeat(64)}`),
    '--tag', 'thumbs-42:latest');
  assert.equal(out.status, 1);
  const text = out.lines.join('\n');
  assert.match(text, /has already passed/);
  assert.match(text, /differs from the digest in FROM/);
  assert.match(text, /uses latest/);
});

test('a later stage may build FROM an earlier pinned stage, and an unpinned stage fails', t => {
  const staged = thin().replace(`FROM slot-build@${BASE}`, `FROM slot-build@${BASE} AS build\nRUN make\nFROM build`);
  const ok = run(t, staged, '--tag', 'thumbs-42:vips');
  assert.equal(ok.status, 0, ok.lines.join('\n'));
  const loose = run(t, `FROM node:24 AS web\nRUN npm ci\n${thin()}`, '--tag', 'thumbs-42:vips');
  assert.equal(loose.status, 1);
  assert.match(loose.lines.join('\n'), /FROM node:24 is not pinned/);
});

test('a final stage built FROM an earlier stage keeps the labels that stage set', t => {
  const staged = thin().replace('USER root', 'USER root\nFROM build\nRUN true').replace(`FROM slot-build@${BASE}`, `FROM slot-build@${BASE} AS build`);
  const ok = run(t, staged, '--tag', 'thumbs-42:vips');
  assert.equal(ok.status, 0, ok.lines.join('\n'));
  const missing = run(t, staged.replace(' \\\n      psyche.owner=thumbs', ''), '--tag', 'thumbs-42:vips');
  assert.equal(missing.status, 1);
  assert.deepEqual(missing.lines.map(l => l.replace(/^.*?:\d+: /, '')), ['label psyche.owner is missing']);
});

test('a layer that takes the base digest as a build argument passes once the builder gives it', t => {
  const recipe = thin().replaceAll(BASE, '${BASE_DIGEST}').replace('FROM ', 'ARG BASE_DIGEST\nFROM ').replace('\nLABEL', '\nARG BASE_DIGEST\nLABEL');
  const given = run(t, recipe, '--tag', 'thumbs-42:vips', '--build-arg', `BASE_DIGEST=${BASE}`);
  assert.equal(given.status, 0, given.lines.join('\n'));
  const unset = run(t, recipe, '--tag', 'thumbs-42:vips');
  assert.equal(unset.status, 1);
  assert.match(unset.lines.join('\n'), /is not pinned/);
});

test('an ARG declared only before FROM does not reach the stage, as in docker build', t => {
  const recipe = thin().replaceAll(BASE, '${BASE_DIGEST}').replace('FROM ', 'ARG BASE_DIGEST\nFROM ');
  const out = run(t, recipe, '--tag', 'thumbs-42:vips', '--build-arg', `BASE_DIGEST=${BASE}`);
  assert.equal(out.status, 1);
  assert.deepEqual(out.lines.map(l => l.replace(/^.*?:\d+: /, '')), ['label psyche.base.digest must be the sha256:<digest> of the base in FROM']);
});

test('a base image with an owner, a source and no task-only label passes', t => {
  const out = run(t, 'FROM ubuntu:26.04\nLABEL psyche.image.role=base psyche.owner=node psyche.source=images/base/Dockerfile\nRUN true\n', '--base');
  assert.equal(out.status, 0, out.lines.join('\n'));
});

test('a base image that carries task-only labels or no owner fails', t => {
  const out = run(t, `FROM ubuntu:26.04\nLABEL psyche.image.role=base psyche.source=x psyche.image.expires=2027-01-01 psyche.base.digest=${BASE}\n`, '--base');
  assert.equal(out.status, 1);
  const text = out.lines.join('\n');
  assert.match(text, /psyche.owner is missing/);
  assert.equal(out.lines.filter(l => /belongs on task images only/.test(l)).length, 2);
});
