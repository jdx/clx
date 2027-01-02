// Public status only. Nesting follows async execution, even under Promise.all.
import { AsyncLocalStorage } from 'node:async_hooks'
import { closeSync, fstatSync, openSync, writeSync, constants } from 'node:fs'
import { Socket } from 'node:net'
import { randomUUID } from 'node:crypto'
const current = new AsyncLocalStorage()
// libuv drives the Unix pipe in nonblocking mode. Keep at most one
// bounded buffer and stop reporting if the host stops draining it.
let pipe, pendingTimeout
function sendUnix(fd, data) {
  if (!Number.isSafeInteger(fd) || fd < 3) return false
  if (!pipe) {
    if (!fstatSync(fd).isFIFO()) return false
    pipe = new Socket({ fd, readable: false, writable: true, highWaterMark: 4096 })
    pipe.on('error', () => {})
    pipe.unref()
  }
  if (pipe.destroyed || pipe.writableNeedDrain) return false
  pipe.write(data)
  if (pipe.writableLength > 0 && !pendingTimeout) {
    pendingTimeout = setTimeout(() => {
      pendingTimeout = undefined
      if (pipe.writableLength > 0) pipe.destroy()
    }, 50).unref()
  }
  return true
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
    return sendUnix(fd, data)
  } catch { return false }
  finally { if (handle !== undefined) { try { closeSync(handle) } catch {} } }
}

export async function activity(label, work, { total, unit = 'items' } = {}) {
  const id = 'js.' + randomUUID()
  const parent = current.getStore() ?? process.env.CLX_PARENT_ID ?? 'root'
  let active = send({ event: 'start', label, parent, id, total, unit: total === undefined ? undefined : unit })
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
    emit('finish', { outcome })
    active = false
  }
}
