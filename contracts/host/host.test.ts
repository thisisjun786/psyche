// SPDX-License-Identifier: MIT
import { strict as assert } from 'node:assert'
import { test } from 'node:test'
import cases from './cases.json' with { type: 'json' }
import { decode } from './host.ts'

test('interpret the shared host examples', () => {
  for (const [direction, frame, expected] of cases) {
    assert.ok(direction === 'event' || direction === 'request')
    assert.equal(decode(direction, frame), expected, JSON.stringify(frame))
  }
})
