// Public status only. Nesting follows async execution, even under Promise.all.
import { AsyncLocalStorage } from 'node:async_hooks'
import { closeSync, fstatSync, openSync, writeSync, constants } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
const current = new AsyncLocalStorage()
// O_NONBLOCK belongs to the shared open file description. On Linux
// reopen the pipe independently, otherwise isolate the blocking write
// in a short-lived POSIX helper with a deadline.
let retryAfter = 0
function sendUnix(fd, data, event) {
  if (event !== 'finish' && performance.now() < retryAfter) return false
  if (!Number.isSafeInteger(fd) || fd < 3 || !fstatSync(fd).isFIFO()) return false
  if (process.platform === 'linux') {
    let copy
    try {
      copy = openSync('/proc/self/fd/' + fd, constants.O_WRONLY | constants.O_NONBLOCK)
    } catch {} // procfs may be unavailable
    if (copy !== undefined) {
      try { return writeSync(copy, data) === data.length }
      finally { closeSync(copy) }
    }
  }
  // Never interpolate data into a script or put it on the command line.
  const result = spawnSync('/bin/sh', ['-c', `IFS= read -r line && printf '%s\\n' "$line" >&3`], {
    input: data, stdio: ['pipe', 'ignore', 'ignore', fd], timeout: 100, killSignal: 'SIGKILL',
  })
  if (result.status === 0) return true
  if (result.error?.code === 'ETIMEDOUT') {
    retryAfter = performance.now() + 500
    // The write may have landed just before the deadline. Never attach
    // children to an unconfirmed start, but still attempt its finish.
    if (event === 'start') return undefined
  }
  return false
}

function send(row) {
  const env = process.env
  if (env.CLX_PROTOCOL_VERSION !== '1' || /^(1|true)$/i.test(env.CLX_NO_PROGRESS)) return false
  let handle
  try {
    const data = Buffer.from(JSON.stringify(row) + '\n')
    if (data.length > 512) return false
    if (process.platform === 'win32') {
      if (!/^[0-9a-f]{32}$/.test(env.CLX_PROGRESS_SLOT)) return false
      handle = openSync('\\\\.\\mailslot\\clx-' + env.CLX_PROGRESS_SLOT, constants.O_WRONLY)
      return writeSync(handle, data) === data.length
    }
    const fd = Number(env.CLX_PROGRESS_FD)
    return sendUnix(fd, data, row.event)
  } catch { return false }
  finally { if (handle !== undefined) { try { closeSync(handle) } catch {} } }
}

export async function activity(label, work, { total, unit = 'items' } = {}) {
  const id = 'js.' + randomUUID()
  const parent = current.getStore() ?? process.env.CLX_PARENT_ID ?? 'root'
  const started = send({ event: 'start', label, parent, id, total, unit: total === undefined ? undefined : unit })
  let active = started === true
  const emit = (event, fields = {}) => active && send({ event, id, ...fields })
  const job = {
    id, advance: (by = 1) => emit('advance', { by }),
    progress: (done, total, unit = 'items') => emit('progress', { done, total, unit }),
    message: (message, metrics = {}) => emit('message', { message, metrics }),
    waiting: other => emit('waiting', { on: other.id }),
    blocked: (kind = 'question') => emit('blocked', { kind }),
    resume: () => emit('resume'),
  }
  let outcome = 'failure'
  try {
    const result = await current.run(active ? id : parent, work, job)
    outcome = 'success'
    return result
  } finally {
    if (started !== false) send({ event: 'finish', id, outcome })
    active = false
  }
}
