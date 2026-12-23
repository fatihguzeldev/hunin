import { appendFileSync } from 'node:fs';
import process from 'node:process';
import { threadId } from 'node:worker_threads';

let sequence = 0;

export function observe(kind, name, value = null, unit = '', operation = '') {
  const path = process.env.HUNIN_SDK;
  if (!path) return;
  const row = {
    kind,
    name,
    value,
    unit,
    operation,
    pid: process.pid,
    worker: String(threadId),
    producer: `worker-${threadId}`,
    sequence: ++sequence,
    unix_ms: Date.now(),
  };
  appendFileSync(path, JSON.stringify(row) + '\n');
}
