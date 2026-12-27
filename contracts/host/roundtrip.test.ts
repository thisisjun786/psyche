// SPDX-License-Identifier: MIT
import { strict as assert } from 'node:assert'
import { execFileSync } from 'node:child_process'
import { test } from 'node:test'
import { decode } from './host.ts'

test('an external host can complete a session through the public pipe', () => {
  const requests = [
    { type: 'prompt', id: 1, text: 'Check tide' },
    { type: 'words', id: 2, run: '1', when: 'follow', text: 'at noon' },
    { type: 'stop', id: 3, run: '1' },
    { type: 'prompt', id: 4, text: 'Check berth' },
    { type: 'words', id: 5, run: '1', when: 'interrupt', text: 'stale' },
    { type: 'words', id: 6, run: '4', when: 'follow', text: 'at dusk' },
  ]
  const output = execFileSync('cargo', [
    'run', '--quiet', '--locked', '-p', 'psyche-outlets', '--features', 'host', '--example', 'harbor',
  ], { encoding: 'utf8', input: requests.map(frame => JSON.stringify(frame) + '\n').join('') })
  const events = output.trimEnd().split('\n').map(line => JSON.parse(line))
  assert.deepEqual(events.map(event => decode('event', event)),
    ['ready', 'running', 'running', 'stopped', 'running', 'rejected', 'running', 'completed'])
  assert.equal(events[5].id, 5)
  assert.equal(events.at(-1).answer, 'Check berth at dusk')
})
