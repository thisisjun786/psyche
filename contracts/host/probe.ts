// SPDX-License-Identifier: AGPL-3.0-only
import assert from 'node:assert/strict'
import type { ChildProcessWithoutNullStreams } from 'node:child_process'
import { once } from 'node:events'
import { createInterface } from 'node:readline'
import { Connection } from './host.ts'

/** Exercise a fresh, idle core that keeps working until asked to stop. */
export async function probe(core: ChildProcessWithoutNullStreams, started?: Promise<unknown>) {
  const lines = createInterface({ input: core.stdout })[Symbol.asyncIterator]()
  const pipe = new Connection()
  function send(frame: Record<string, unknown>) {
    core.stdin.write(pipe.request(frame))
  }
  async function expect(meaning: string, expected: object) {
    for (;;) {
      const line = await lines.next()
      assert(!line.done, `EOF waiting for ${JSON.stringify(expected)}`)
      const event = JSON.parse(line.value)
      // Extension events of Psyche Core. Without PostgreSQL it says that records stay in files.
      if (['usage', 'privacy_notice'].includes(event.type)) continue
      assert.equal(pipe.observe(event), meaning, line.value)
      assert.partialDeepStrictEqual(event, expected)
      return event
    }
  }

  await expect('ready', { type: 'ready', resumed: false })
  core.stdin.write('{"type":"status","id":1.0}\n')
  await expect('rejected', { type: 'error', run: null })
  send({ type: 'status', id: 1 })
  await expect('idle', { type: 'status', id: 1, run: null })
  send({ type: 'prompt', id: 2, text: 'Read the guide.' })
  const { run } = await expect('running', { type: 'accepted', id: 2 })
  await started
  const words = { type: 'words', run, when: 'follow', text: 'Summarize it.' }
  send({ ...words, id: 3 })
  await expect('running', { type: 'accepted', id: 3, run })
  send({ type: 'stop', id: 4, run })
  assert.throws(() => send({ ...words, id: 5 }), /No matching live run/)
  await expect('stopped', { type: 'stopped', run })
  // Bypass the client's guard to test the receiving core independently.
  core.stdin.write(JSON.stringify({ ...words, id: 5 }) + '\n')
  await expect('rejected', { type: 'error', id: 5, run: null })

  send({ type: 'prompt', id: 6, text: 'Check berth' })
  const next = await expect('running', { type: 'accepted', id: 6 })
  assert.notEqual(next.run, run)
  assert.throws(() => send({ ...words, id: 7 }), /No matching live run/)
  core.stdin.write(JSON.stringify({ ...words, id: 7, when: 'interrupt' }) + '\n')
  await expect('rejected', { type: 'error', id: 7, run: null })
  const ambiguous = `"run":${JSON.stringify(run)},"run":${JSON.stringify(next.run)}`
  core.stdin.write(`{"type":"words","id":10,${ambiguous},"when":"interrupt","text":"stale"}\n`)
  await expect('rejected', { type: 'error', run: null })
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
