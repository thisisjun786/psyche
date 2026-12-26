import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';

const marker = name => existsSync(new URL(name, import.meta.url));
describe('device trial', () => {
  test('persistent failure', () => assert.ok(!marker('failure')));
  test('one attempt', () => assert.notEqual(process.env.TRIAL_ONCE, 'yes'));
  test('combined changes', () => assert.ok(!(marker('pair-one') && marker('pair-two'))));
  test('migration', () => assert.ok(!existsSync('storage-engine/postgres/migrations/0001_trial.sql')));
});
