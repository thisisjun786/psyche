// SPDX-License-Identifier: AGPL-3.0-only

import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { test, type TestContext } from 'node:test'
import { connect, probe } from './probe.ts'

assert(process.env.PSYCHE_BIN, 'Set PSYCHE_BIN to the built psyche executable')
const psyche = resolve(process.env.PSYCHE_BIN)
const example = resolve(import.meta.dirname, '../../crates/contract/example')

function sandbox(t: TestContext) {
  const cleanup = new AsyncDisposableStack()
  t.after(() => cleanup.disposeAsync())
  const home = mkdtempSync(join(tmpdir(), 'psyche-host-'))
  cleanup.defer(() => rmSync(home, { recursive: true, force: true }))
  const cwd = join(home, 'work')
  mkdirSync(cwd)
  const env = {
    HOME: home,
    TMPDIR: home,
    PSYCHE_HOME: join(home, 'state'),
    PSYCHE_ENGINES: 'none',
    PSYCHE_MODEL: 'test',
    PSYCHE_FORMAT: 'openai-responses',
    ICARUS_API_KEY: 'loopback-only',
  }
  return { cwd, env, cleanup }
}

for (const product of ['bundled', 'external']) {
  test(`Psyche Core v1 with the ${product} product`, { timeout: 15_000 }, async t => {
    const { cwd, env, cleanup } = sandbox(t)
    // Hold the model call open until the host stops the run.
    const gateway = cleanup.use(createServer(request => request.resume()))
    cleanup.defer(() => gateway.closeAllConnections())
    gateway.listen(0, '127.0.0.1')
    await once(gateway, 'listening')
    const address = gateway.address()
    assert(address && typeof address === 'object')
    const modelRequest = once(gateway, 'request')

    const core = spawn(psyche, ['rpc', '--session', 'example'], {
      cwd,
      env: {
        ...env,
        ICARUS_BASE_URL: `http://127.0.0.1:${address.port}`,
        ...(product === 'external' && { PSYCHE_PRODUCT: example, PSYCHE_AGENT: 'mara' }),
      },
    })
    const { closed } = await connect(core, cleanup)
    const { run, send, expect } = await probe(core, modelRequest)
    send({ type: 'stop', id: 9, run })
    await expect('stopped', { type: 'stopped', run })
    core.stdin.end()
    assert.deepEqual(await closed, [130, null]) // Confirmed stop.
  })
}

for (const [fault, declaration] of [
  ['incompatible version', 'made_for: 999.0.0'],
  ['unknown field', 'made_for: 0.1.0-alpha.2\nstop: false'],
]) {
  test(`refuse a product with an ${fault} before ready`, t => {
    const { cwd, env } = sandbox(t)
    const product = join(env.HOME, 'product')
    cpSync(example, product, { recursive: true })
    writeFileSync(join(product, 'product.yaml'), `format: unstable-1\nname: Harbor\n${declaration}\n`)
    const result = spawnSync(psyche, ['rpc'], {
      cwd, encoding: 'utf8', timeout: 5_000, killSignal: 'SIGKILL',
      env: { ...env, ICARUS_BASE_URL: 'http://127.0.0.1:1', PSYCHE_PRODUCT: product },
    })
    assert.ifError(result.error)
    assert.equal(result.stdout, '')
    assert.equal(result.status, 3)
    assert.match(result.stderr, /invalid product contract|incompatible made_for/i)
  })
}
