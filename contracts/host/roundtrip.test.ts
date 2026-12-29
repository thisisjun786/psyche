// SPDX-License-Identifier: AGPL-3.0-only
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { test } from 'node:test'
import { connect, probe } from './probe.ts'

test('an external host completes a session over the public pipe', { timeout: 60_000 }, async t => {
  const cleanup = new AsyncDisposableStack()
  t.after(() => cleanup.disposeAsync())
  const harbor = spawn('cargo', [
    'run', '--quiet', '--locked', '-p', 'psyche-outlets', '--features', 'host', '--example', 'harbor',
  ])
  const { closed } = await connect(harbor, cleanup)
  const { run, expect } = await probe(harbor)
  harbor.stdin.end()
  await expect('completed', { type: 'done', run, answer: 'Check berth at dusk' })
  assert.deepEqual(await closed, [0, null])
})
