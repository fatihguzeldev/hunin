'use strict';

const fs = require('node:fs');
const inspector = require('node:inspector');
const readline = require('node:readline');
const path = require('node:path');
const { fileURLToPath, pathToFileURL } = require('node:url');
// the inspector returns one snapshot. serialize its tables in blocks so
// writing it never requires a second snapshot-sized javascript string.
function writeDurable(filename, value, profile = false) {
  const descriptor = fs.openSync(filename, 'wx', 0o600);
  try {
    const write = (text) => fs.writeFileSync(descriptor, text);
    if (profile) {
      write('{');
      let comma = '';
      for (const [name, field] of Object.entries(value)) {
        if (field === undefined) continue;
        write(comma + JSON.stringify(name) + ':');
        comma = ',';
        if (Array.isArray(field)) {
          write('[');
          let block = '';
          for (let index = 0; index < field.length; index++) {
            block += (index ? ',' : '') + (JSON.stringify(field[index]) ?? 'null');
            if (block.length >= 65536) {
              write(block);
              block = '';
            }
          }
          write(block + ']');
        } else {
          write(JSON.stringify(field));
        }
      }
      write('}');
    } else {
      write(JSON.stringify(value));
    }
    fs.fsyncSync(descriptor);
  } finally {
    fs.closeSync(descriptor);
  }
}
const cleanup = { input: null, socket: null, inspector: false };
async function connectDebugger(url, onScript) {
  const socket = new WebSocket(url);
  cleanup.socket = socket;
  const pending = new Map();
  let nextId = 1;
  socket.addEventListener('message', (event) => {
    const message = JSON.parse(String(event.data));
    if (message.method === 'Debugger.scriptParsed') onScript(message.params);
    if (message.id && pending.has(message.id)) {
      const command = pending.get(message.id);
      pending.delete(message.id);
      clearTimeout(command.timer);
      if (message.error) command.reject(new Error(JSON.stringify(message.error)));
      else command.resolve(message.result);
    }
  });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(
      () => reject(new Error('debugger connection deadline exceeded')),
      5000,
    );
    socket.addEventListener('open', () => {
      clearTimeout(timer);
      resolve();
    }, { once: true });
    socket.addEventListener('error', () => {
      clearTimeout(timer);
      reject(new Error('debugger connection failed'));
    }, { once: true });
  });
  return (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`debugger command deadline exceeded: ${method}`));
      }, 5000);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params }));
    });
}

async function main() {
  const controlToken = process.env.HUNIN_CONTROL_TOKEN;
  const finalizeGate = process.env.HUNIN_FINALIZE_GATE === '1';
  const writeControl = process.stdout.write.bind(process.stdout);
  if (!controlToken) throw new Error('missing launch token');
  const controlLine = (name) => writeControl(name + ' ' + controlToken + '\n');
  if (process.env.HUNIN_CONTROL_PROTOCOL === 'nonce-start-lines') {
    controlLine('HUNIN_STARTED');
  }
  const [workloadPath, profilePath, reportPath, ...options] = process.argv.slice(2);
  for (const value of [workloadPath, profilePath, reportPath]) {
    if (!value || !path.isAbsolute(value)) throw new Error('helper paths must be absolute');
  }
  // bun's loader and debugger urls use conventional windows paths, not rust's verbatim spelling.
  const workload = fs.realpathSync.native(workloadPath);
  const captureScripts = process.env.HUNIN_SCRIPT_SOURCES === '1';
  const bunInspector = captureScripts && process.versions.bun;
  const isWorkload = (filename) => {
    // a build can disappear between loading and bun's script enumeration.
    if (bunInspector && filename === workload) return true;
    try {
      return fs.realpathSync.native(filename) === workload;
    } catch {
      return false;
    }
  };
  if (bunInspector) {
    if (inspector.url()) throw new Error('prepared helper does not own an existing inspector');
    inspector.open(0, '127.0.0.1', false);
    if (!inspector.url()) throw new Error('Bun inspector did not publish an endpoint');
    cleanup.inspector = true;
  }
  const session = new inspector.Session();
  session.connect();
  const post = (method, args = {}) =>
    new Promise((resolve, reject) => {
      session.post(method, args, (error, result) => error ? reject(error) : resolve(result));
    });
  const workloadScripts = [];
  let debugPost = post;
  if (captureScripts) {
    const onScript = (params) => {
      let filename = params.url;
      try {
        if (filename.startsWith('file:')) filename = fileURLToPath(filename);
      } catch {
        return;
      }
      if (isWorkload(filename)) {
        workloadScripts.push({ scriptId: params.scriptId, url: params.url });
      }
    };
    if (bunInspector) {
      // bun can enumerate loaded scripts after stop. debugging during work distorts cpu profiles.
      debugPost = await connectDebugger(inspector.url(), onScript);
    } else {
      session.on('Debugger.scriptParsed', ({ params }) => onScript(params));
      await debugPost('Debugger.enable');
    }
  }
  await post('Profiler.enable');
  await post('Profiler.setSamplingInterval', { interval: 1000 });
  const input = readline.createInterface({ input: process.stdin });
  cleanup.input = input;
  const commands = input[Symbol.asyncIterator]();
  controlLine('HUNIN_READY');
  const first = await commands.next();
  const command = first.done ? 'EOF' : first.value;
  if (command !== 'HUNIN_GO') {
    session.disconnect();
    if (command === 'HUNIN_STOP' || command === 'EOF') return;
    throw new Error('invalid prepared-work gate command');
  }
  const observe = !process.versions.deno && !process.versions.bun && options.includes('--http');
  const finishRequests = observe ? require('./requests.cjs')(workload) : null;
  let workStartNs = null;
  let workEndNs;
  let probe;
  let recorder;
  const bootstrap = options.indexOf('--bootstrap');
  if (bootstrap !== -1) await import(pathToFileURL(options[bootstrap + 1]).href);
  if (options.includes('--sdk-v1')) {
    const { createRecorder } = await import('./hunin.mjs');
    probe = (await import(pathToFileURL(workload).href)).run;
    if (typeof probe !== 'function') throw new Error('probe must export run()');
    // freeze the recorder clock while the inspector starts and drains its snapshot.
    const now = () =>
      workStartNs === null ? 0 : Number((workEndNs ?? process.hrtime.bigint()) - workStartNs);
    recorder = createRecorder(now, process.env.HUNIN_RECORDS);
  }
  let output = null;
  let outcome = 'completed';
  let failure;
  const startBeforeNs = process.hrtime.bigint().toString();
  await post('Profiler.start');
  workStartNs = process.hrtime.bigint();
  try {
    if (recorder) {
      output = await probe(recorder.hunin);
    } else {
      const module = require(workload);
      if (typeof module.run !== 'function') throw new Error('prepared workload must export run()');
      output = await module.run();
    }
  } catch (error) {
    outcome = 'application_failed';
    failure = error;
  } finally {
    workEndNs = process.hrtime.bigint();
  }
  const stopBeforeNs = process.hrtime.bigint().toString();
  const { profile } = await post('Profiler.stop');
  const stopAfterNs = process.hrtime.bigint().toString();
  const http = finishRequests?.();
  const applicationError = outcome === 'completed' ? null : String(failure?.stack || failure);
  if (recorder && outcome === 'completed') output = recorder.finish(output);
  if (captureScripts) {
    if (bunInspector) await debugPost('Debugger.enable');
    for (const node of profile.nodes) {
      const identity = node.callFrame;
      let filename = identity.url;
      try {
        if (filename.startsWith('file:')) filename = fileURLToPath(filename);
      } catch {
        continue;
      }
      if (
        isWorkload(filename) &&
        !workloadScripts.some((script) => script.scriptId === identity.scriptId)
      ) {
        workloadScripts.push({ scriptId: identity.scriptId, url: identity.url });
      }
    }
  }
  const scripts = [];
  const crypto = captureScripts ? require('node:crypto') : null;
  for (
    const identity of new Map(workloadScripts.map((script) => [script.scriptId, script])).values()
  ) {
    const { scriptSource } = await debugPost('Debugger.getScriptSource', {
      scriptId: identity.scriptId,
    });
    if (Buffer.byteLength(scriptSource) > 512 * 1024) {
      throw new Error('executed script identity exceeds source budget');
    }
    scripts.push({
      ...identity,
      sha256: crypto.createHash('sha256').update(scriptSource).digest('hex'),
      source: scriptSource,
    });
  }
  if (captureScripts && !scripts.length) {
    throw new Error('runtime exposed no matching executed workload script');
  }
  session.disconnect();
  if (cleanup.socket) {
    cleanup.socket.close();
    cleanup.socket = null;
  }
  if (bunInspector) {
    inspector.close();
    cleanup.inspector = false;
  }
  writeDurable(profilePath, profile, true);
  writeDurable(reportPath, {
    outcome,
    output,
    applicationError,
    http,
    pid: process.pid,
    runtime: process.versions,
    scripts,
    profilePath,
    samplingIntervalUs: 1000,
    sourceClock: 'v8 profile microseconds; not implicitly the helper hrtime clock',
    helperClock: 'process.hrtime nanoseconds',
    startBeforeNs,
    startAfterNs: workStartNs.toString(),
    stopBeforeNs,
    stopAfterNs,
    workStartNs: workStartNs.toString(),
    workEndNs: workEndNs.toString(),
  });
  if (finalizeGate) {
    controlLine('HUNIN_WORK_COMPLETE');
    const final = await commands.next();
    const finish = final.done ? 'EOF' : final.value;
    if (!['HUNIN_EXIT', 'HUNIN_STOP', 'EOF'].includes(finish)) {
      throw new Error('invalid finalize gate command');
    }
  }
  input.close();
  process.stdin.pause();
  if (outcome !== 'completed') process.exitCode = 1;
}

main().catch((error) => {
  process.stderr.write(String(error.stack || error) + '\n');
  process.exitCode = 1;
}).finally(() => {
  if (cleanup.socket) cleanup.socket.close();
  if (cleanup.inspector) inspector.close();
  if (cleanup.input) cleanup.input.close();
  process.stdin.pause();
});
