'use strict';
const {Session} = require('node:inspector');
const {threadId} = require('node:worker_threads');
const {appendFileSync, writeFileSync} = require('node:fs');
const {pathToFileURL} = require('node:url');
const {createHash} = require('node:crypto');
const output = name => require('node:path').join(__dirname, name);

if (!process.env.HUNIN_NODE_OWNER || process.env.HUNIN_NODE_OWNER === String(process.pid)) {
  process.env.HUNIN_NODE_OWNER = String(process.pid);
  const expect = worker => appendFileSync(output('isolates.jsonl'),
    JSON.stringify({pid:process.pid, worker}) + '\n');
  expect(threadId);
  process.on('worker', worker => expect(worker.threadId));
  const session = new Session();
  session.connect();
  const loaded = scripts(session);
  session.post('Profiler.enable');
  session.post('Profiler.start');
  process.once('exit', () => {
    session.post('Profiler.stop', (error, result) => {
      try {
        if (!error) publish(result.profile, threadId, 'node', process.pid, process.version, loaded);
      } catch {
        // The collector rejects a registered worker without both files.
      } finally {
        session.disconnect();
      }
    });
  });
}
