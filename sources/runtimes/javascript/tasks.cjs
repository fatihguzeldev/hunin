'use strict';
const {createHook} = require('node:async_hooks');
const {appendFileSync} = require('node:fs');
const {threadId} = require('node:worker_threads');
const output = require('node:path').join(__dirname, 'tasks.jsonl');
if (!process.env.HUNIN_NODE_OWNER || process.env.HUNIN_NODE_OWNER === String(process.pid)) {
  process.env.HUNIN_NODE_OWNER = String(process.pid);
  collect(threadId, process.pid, done => process.once('exit',done), 'node');
}
