// SPDX-License-Identifier: AGPL-3.0-only
import spec from '../../crates/outlets/src/host/v1.json' with { type: 'json' }

type Frame = Record<string, unknown>
type Shape = { fields: Record<string, string | string[]>, meaning: string, nullRun?: string }

function matches(rule: string | string[], value: unknown): boolean {
  if (Array.isArray(rule)) return typeof value === 'string' && rule.includes(value)
  if (rule.endsWith('?')) return value === null || matches(rule.slice(0, -1), value)
  switch (rule) {
    case 'id':
    case 'uint':
      return typeof value === 'number' && Number.isInteger(value) &&
        value >= (rule === 'id' ? 1 : 0) && value <= spec.maxInteger
    case 'bool': return typeof value === 'boolean'
    case 'string': return typeof value === 'string' && value.isWellFormed()
    case 'strings': return Array.isArray(value) && value.every(item => matches('string', item))
    case 'nonblank': return matches('string', value) && /\P{White_Space}/u.test(value as string)
    case 'token': return matches('nonblank', value) && !/[\p{White_Space}\p{Cc}]/u.test(value as string)
    default: return false
  }
}

/** Classify one parsed JSON frame. Only a supported ready frame opens a connection. */
export function decode(direction: 'request' | 'event', value: unknown): string {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return 'invalid'
  const frame = value as Frame
  const shapes: Record<string, Shape> = spec[direction]
  if (typeof frame.type !== 'string' || !Object.hasOwn(shapes, frame.type)) return 'invalid'
  const { fields, meaning, nullRun } = shapes[frame.type]
  // A core can say more in an event than the table asks for. A request is exact.
  if (direction === 'request' && Object.keys(frame).length !== Object.keys(fields).length + 1) return 'invalid'
  for (const [name, rule] of Object.entries(fields)) {
    if (!Object.hasOwn(frame, name) || !matches(rule, frame[name])) return 'invalid'
  }
  if (frame.type === 'ready' && frame.version !== spec.version) return 'incompatible'
  if (nullRun && frame.run === null) return nullRun
  return meaning === '$when' ? String(frame.when) : meaning
}

/** One client per pipe. Call observe in wire order and write only complete request lines. */
export class Connection {
  #ready = false
  #run: string | null = null
  #stopping = false
  #ids = new Set<number>()

  observe(event: Frame): string {
    const meaning = decode('event', event)
    if (meaning === 'incompatible') {
      this.#ready = false
      throw new Error(`Core speaks version ${event.version}, client speaks ${spec.version}.`)
    }
    if (meaning === 'ready' && !this.#ready) {
      this.#ready = true
    } else if (!this.#ready || meaning === 'invalid' || meaning === 'ready') {
      throw new Error('Unexpected host event.')
    } else if (meaning === 'running') {
      if (this.#run !== null && this.#run !== event.run) throw new Error('Unexpected run change.')
      this.#run = event.run as string
    } else if (meaning === 'stopping' && this.#run === event.run) {
      this.#stopping = true
    } else if (['completed', 'failed', 'stopped'].includes(meaning) && this.#run === event.run) {
      this.#run = null
      this.#stopping = false
    }
    return meaning
  }

  request(frame: Frame): string {
    const meaning = decode('request', frame)
    if (!this.#ready || meaning === 'invalid') throw new Error('Invalid request or missing greeting.')
    if (meaning === 'start' && this.#run !== null) throw new Error('Run in progress.')
    if ('run' in frame && (this.#run !== frame.run || (this.#stopping && meaning !== 'cancel'))) {
      throw new Error('No matching live run.')
    }
    const line = JSON.stringify(frame) + '\n'
    if (new TextEncoder().encode(line).length > spec.maxRequestBytes) throw new Error('Request too large.')
    const id = frame.id as number
    if (this.#ids.has(id)) throw new Error('Duplicate request ID.')
    this.#ids.add(id)
    if (meaning === 'cancel') this.#stopping = true
    return line
  }
}
