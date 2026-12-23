import { appendFileSync } from 'node:fs';
import process from 'node:process';
import { randomUUID } from 'node:crypto';
import { AsyncLocalStorage, executionAsyncId } from 'node:async_hooks';
import { threadId } from 'node:worker_threads';

const context = 'worker-' + threadId;
const producer = randomUUID();
const tasks = new AsyncLocalStorage();
let sequence = 0;

function emit(kind, name, fields) {
  const path = process.env.HUNIN_SDK;
  if (!path) return;
  const asyncId = executionAsyncId();
  const row = {
    kind, name, ...fields,
    pid: process.pid,
    worker: String(threadId),
    producer,
    context,
    task: tasks.getStore(),
    runtime_task: asyncId > 0 ? context + '/async-' + asyncId : undefined,
    sequence: ++sequence,
    unix_ms: Date.now(),
    source_ns: Math.round(performance.now() * 1e6),
    clock: 'performance.now/' + context,
    time_origin_ms: performance.timeOrigin,
  };
  appendFileSync(path, JSON.stringify(row) + '\n');
}

export function observe(kind, name, value = null, unit = '', operation = '', { fields, links } = {}) {
  emit(kind, name, { value, unit, operation, fields, links });
}

// Pass the returned string in the application's message. A matching name or
// overlapping time alone does not establish that a message crossed workers.
export function handoff() {
  const task = tasks.getStore();
  if (!task) throw Error('handoff requires an active task');
  const transfer = randomUUID();
  emit('event', 'handoff_sent', { transfer, links: [
    { from: { task }, to: { transfer }, type: 'send', authority: 'application' },
  ] });
  return transfer;
}

export function runTask(name, callback, transfer) {
  const task = randomUUID();
  const links = [];
  if (transfer !== undefined) {
    if (typeof transfer !== 'string' || !transfer) throw Error('invalid handoff');
    links.push({ from: { transfer }, to: { task }, type: 'receive', authority: 'application' });
  } else if (tasks.getStore()) {
    links.push({ from: { task: tasks.getStore() }, to: { task }, type: 'nested task', authority: 'application' });
  }
  return tasks.run(task, () => {
    emit('event', 'task_entry', { label: name, transfer, links });
    return callback();
  });
}
