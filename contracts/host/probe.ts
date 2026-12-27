// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import type { ChildProcessWithoutNullStreams } from 'node:child_process'
import { once } from 'node:events'
import { createInterface } from 'node:readline'
import { decode } from './host.ts'

/** Exercise a fresh, idle core that keeps working until asked to stop. */
export async function probe(core: ChildProcessWithoutNullStreams, started?: Promise<unknown>) {
  const lines = createInterface({ input: core.stdout })[Symbol.asyncIterator]()
  function send(frame: object) {
    assert.notEqual(decode('request', frame), 'invalid')
    core.stdin.write(JSON.stringify(frame) + '\n')
  }
  async function expect(meaning: string, expected: object) {
    for (;;) {
      const line = await lines.next()
      assert(!line.done, `EOF waiting for ${JSON.stringify(expected)}`)
      const event = JSON.parse(line.value)
      if (event.type === 'usage') continue
      assert.equal(decode('event', event), meaning, line.value)
      assert.partialDeepStrictEqual(event, expected)
      return event
    }
  }

  await expect('ready', { type: 'ready', resumed: false })
  send({ type: 'status', id: 1 })
  await expect('idle', { type: 'status', id: 1, run: null })
  send({ type: 'prompt', id: 2, text: 'Read the guide.' })
  const { run } = await expect('running', { type: 'accepted', id: 2 })
  await started
  const words = { type: 'words', run, when: 'follow', text: 'Summarize it.' }
  send({ ...words, id: 3 })
  await expect('running', { type: 'accepted', id: 3, run })
  send({ type: 'stop', id: 4, run })
  await expect('stopped', { type: 'stopped', run })
  send({ ...words, id: 5 })
  await expect('rejected', { type: 'error', id: 5, run: null })

  send({ type: 'prompt', id: 6, text: 'Check berth' })
  const next = await expect('running', { type: 'accepted', id: 6 })
  assert.notEqual(next.run, run)
  send({ ...words, id: 7, when: 'interrupt' })
  await expect('rejected', { type: 'error', id: 7, run: null })
  send({ ...words, id: 8, run: next.run, text: 'at dusk' })
  await expect('running', { type: 'accepted', id: 8, run: next.run })
  return { run: next.run, send, expect }
}

export async function connect(core: ChildProcessWithoutNullStreams, cleanup: AsyncDisposableStack) {
  await once(core, 'spawn')
  core.stderr.pipe(process.stderr)
  const closed = once(core, 'close')
  cleanup.defer(async () => {
    core.kill('SIGKILL')
    await closed
  })
  return { closed }
}
