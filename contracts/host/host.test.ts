// SPDX-License-Identifier: MIT
import { strict as assert } from 'node:assert'
import { test } from 'node:test'
import cases from './cases.json' with { type: 'json' }
import { Connection, decode } from './host.ts'

test('interpret the shared host examples', () => {
  for (const [direction, frame, expected] of cases) {
    assert.ok(direction === 'event' || direction === 'request')
    assert.equal(decode(direction, frame), expected, JSON.stringify(frame))
  }
})

test('a client stops writing to a run before its terminal event arrives', () => {
  const pipe = new Connection()
  const prompt = { type: 'prompt', id: 1, text: 'tide' }
  assert.throws(() => pipe.request(prompt))
  const hello = { type: 'ready', version: 2, session: 'pier', resumed: false }
  assert.throws(() => pipe.observe(hello), /2.*1/)
  assert.throws(() => pipe.request(prompt))

  pipe.observe({ ...hello, version: 1 })
  assert.equal(pipe.request(prompt), JSON.stringify(prompt) + '\n')
  const acceptance = { type: 'accepted', id: 1, run: 'old', message: 'm1' }
  pipe.observe(acceptance)
  pipe.request({ type: 'stop', id: 2, run: 'old' })
  const words = { type: 'words', id: 3, run: 'old', when: 'follow', text: 'late' }
  assert.throws(() => pipe.request(words))
  pipe.observe({ type: 'status', id: 4, run: 'old' })
  assert.throws(() => pipe.request(words))
  pipe.observe({ type: 'stopped', seq: 1, run: 'old' })
  pipe.request({ ...prompt, id: 5 })
  pipe.observe({ ...acceptance, id: 5, run: 'new' })
  assert.throws(() => pipe.request(words))
  const current = { ...words, run: 'new' }
  assert.equal(pipe.request(current), JSON.stringify(current) + '\n')
})
