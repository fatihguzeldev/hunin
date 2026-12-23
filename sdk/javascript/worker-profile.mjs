// Deno and Bun do not inherit the main profiler. Wrap one worker callback,
// including its asynchronous work, before explicitly closing the worker.
import process from 'node:process';
import {isMainThread, threadId} from 'node:worker_threads';
import {appendFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {createHash} from 'node:crypto';

async function v8() {
  const {Session} = await import('node:inspector');
  const session = new Session();
  session.connect();
  const post = command => new Promise((resolve, reject) =>
    session.post(command, (error, result) => error ? reject(error) : resolve(result)));
  const scripts = [];
  let omitted_scripts = 0;
  session.on('Debugger.scriptParsed', ({params}) => {
    const {scriptId, url, executionContextId, hash} = params;
    if (scripts.length < 4096 && url.length < 4096) {
      scripts.push({scriptId, url, executionContextId, sha256:hash, reason:'worker metadata only'});
    } else {
      omitted_scripts++;
    }
  });
  try {
    await post('Debugger.enable');
    await post('Profiler.enable');
    await post('Profiler.start');
  } catch (error) {
    session.disconnect();
    throw error;
  }
  return async () => {
    try {
      const {profile} = await post('Profiler.stop');
      const seen = new Set(profile.nodes.map(node => node.callFrame.scriptId));
      return [profile, {engine:'v8', runtime:'deno', version:Deno.version.deno,
        scripts:scripts.filter(s => seen.has(s.scriptId)), omitted_scripts}];
    } finally {
      session.disconnect();
    }
  };
}

async function jsc() {
  const {startSamplingProfiler, samplingProfilerStackTraces} = await import('bun:jsc');
  startSamplingProfiler();
  return () => [samplingProfilerStackTraces(),
    {engine:'javascriptcore', runtime:'bun', version:Bun.version}];
}

let used = false;
export async function profileWorker(callback) {
  const dir = process.env.HUNIN_JS_PROFILE;
  if (!dir || isMainThread) return callback();
  if (used) throw Error('only one CPU profile per worker');
  used = true;
  const identity = {pid:process.pid, worker:threadId};
  appendFileSync(join(dir,'isolates.jsonl'), JSON.stringify(identity)+'\n');
  let stop;
  try {
    stop = await (typeof Bun === 'undefined' ? v8() : jsc());
  } catch {
    // The program has already started and this worker is registered.
    // Missing output marks it partial, just as on failure during export.
    return callback();
  }
  try {
    return await callback();
  } finally {
    try {
      const [profile, info] = await stop();
      const data = JSON.stringify(profile);
      const sha256 = createHash('sha256').update(data).digest('hex');
      writeFileSync(join(dir, threadId+'.cpuprofile'), data, {flag:'wx'});
      writeFileSync(join(dir, threadId+'.json'), JSON.stringify({...identity,...info,sha256}), {flag:'wx'});
    } catch {
      // The worker registration makes missing files observable. Preserve
      // the callback's own result or exception even if profiling fails.
    }
  }
}
