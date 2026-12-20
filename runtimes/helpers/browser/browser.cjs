'use strict';

const controlWrite = process.stdout.write.bind(process.stdout);
const controlToken = process.env.HUNIN_CONTROL_TOKEN;
const finalizeGate = process.env.HUNIN_FINALIZE_GATE === '1';
const emitControl = (marker) => controlWrite(`${marker} ${controlToken}\n`);

const fs = require('node:fs');
const path = require('node:path');
const readline = require('node:readline');
const crypto = require('node:crypto');
const { browserPath } = require('./tools.cjs');

function writeNew(filename, value) {
  const fd = fs.openSync(filename, 'wx', 0o600);
  try {
    fs.writeFileSync(fd, JSON.stringify(value));
    fs.fsyncSync(fd);
  } finally {
    fs.closeSync(fd);
  }
}

function seal(area, descriptor, name) {
  if (descriptor.profileFile !== name) throw new Error('unexpected browser export');
  const hash = crypto.createHash('sha256');
  const buffer = Buffer.allocUnsafe(128 * 1024);
  const fd = fs.openSync(path.join(area, name), 'r');
  try {
    if (!fs.fstatSync(fd).isFile()) throw new Error('invalid browser export');
    let bytes = 0;
    for (;;) {
      const size = fs.readSync(fd, buffer);
      if (!size) break;
      hash.update(buffer.subarray(0, size));
      bytes += size;
    }
    descriptor.profileBytes = bytes;
    descriptor.profileSha256 = hash.digest('hex');
  } finally {
    fs.closeSync(fd);
  }
}

// use a real classic script so the browser records the exact bundle bytes.
// keep the blob available to the debugger for the life of the disposable page.
async function loadProject(source) {
  const entry = globalThis.run;
  const script = document.createElement('script');
  script.src = URL.createObjectURL(new Blob([source], { type: 'text/javascript' }));
  let failure;
  const onError = (event) => {
    failure = new Error(event.message);
  };
  globalThis.addEventListener('error', onError);
  try {
    await new Promise((resolve, reject) => {
      script.onload = resolve;
      script.onerror = () => reject(new Error('project script failed to load'));
      document.head.appendChild(script);
    });
  } finally {
    globalThis.removeEventListener('error', onError);
  }
  if (failure) throw failure;
  if (globalThis.run !== entry) throw new Error('project script replaced the probe');
  return true;
}

async function capture(command, observation, preparedDriver, save, project) {
  const report = {
    outcome: 'stopped_before_work',
    output: null,
    applicationError: null,
    runtime: observation.version,
    workStartNs: null,
    workEndNs: null,
    clock: 'page performance.now() around run through settlement; precision depends on browser',
  };
  if (command !== 'HUNIN_GO') return { report };
  let payload;
  const failed = (error) => {
    report.outcome = 'application_failed';
    report.applicationError = String(error?.stack || error);
  };
  try {
    const input = preparedDriver ? await preparedDriver.input() : null;
    const encoded = JSON.stringify(input);
    if (Buffer.byteLength(encoded) > 4 * 1024 * 1024) {
      throw new Error('prepared browser input exceeds budget');
    }
    payload = JSON.parse(encoded);
    if (project !== undefined) {
      const loaded = await observation.evaluate(`(${loadProject})(${JSON.stringify(project)})`);
      if (loaded !== true) throw new Error('project script failed to initialize');
    }
  } catch (error) {
    failed(error);
    return { report };
  }

  await observation.start(payload);
  let result, profile, exportError;
  try {
    const measured = await observation.run();
    if (typeof measured?.ok !== 'boolean') throw new Error('missing browser workload result');
    result = measured;
  } catch (error) {
    failed(error);
  } finally {
    try {
      profile = await observation.stop(save);
    } catch (error) {
      exportError = error;
    }
  }
  if (result) {
    const start = Math.round(result.startMs * 1e6);
    const end = Math.round(result.endMs * 1e6);
    if (
      Number.isFinite(result.startMs) && Number.isFinite(result.endMs) &&
      Number.isSafeInteger(start) && Number.isSafeInteger(end) && start >= 0 && end >= start
    ) {
      report.workStartNs = String(start);
      report.workEndNs = String(end);
    }
    try {
      if (!result.ok) throw new Error(result.error);
      const output = result.value;
      if (Buffer.byteLength(JSON.stringify(output)) > 4 * 1024 * 1024) {
        throw new Error('prepared browser output exceeds budget');
      }
      report.output = preparedDriver ? await preparedDriver.output(output) : output;
      report.outcome = 'completed';
    } catch (error) {
      failed(error);
    }
  }
  if (exportError) throw exportError;
  return { profile, report };
}

async function main() {
  if (!controlToken) throw new Error('missing launch token');
  const [kind, browser, driver, workload, area, digest] = process.argv.slice(2).map((value) =>
    browserPath(value)
  );
  for (const filename of [browser, workload, area]) {
    if (!path.isAbsolute(filename)) throw new Error('browser paths must be absolute');
  }
  let project;
  if (digest !== undefined) {
    const bytes = fs.readFileSync(path.join(area, 'project.js'));
    if (crypto.createHash('sha256').update(bytes).digest('hex') !== digest) {
      throw new Error('browser bootstrap identity changed');
    }
    project = bytes.toString('utf8');
  }
  let preparedDriver;
  if (process.env.HUNIN_BROWSER_DRIVER) {
    const filename = fs.realpathSync(process.env.HUNIN_BROWSER_DRIVER);
    const bytes = fs.readFileSync(filename);
    if (
      bytes.length > 1024 * 1024 ||
      crypto.createHash('sha256').update(bytes).digest('hex') !==
        process.env.HUNIN_BROWSER_DRIVER_SHA256
    ) throw new Error('prepared browser driver identity changed');
    preparedDriver = require(filename);
    if (typeof preparedDriver.input !== 'function' || typeof preparedDriver.output !== 'function') {
      throw new Error('prepared browser driver must expose input and output');
    }
  }
  const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  const commands = input[Symbol.asyncIterator]();
  const started = () => {
    if (process.env.HUNIN_CONTROL_PROTOCOL === 'nonce-start-lines') {
      emitControl('HUNIN_STARTED');
    }
  };
  let observation;
  try {
    switch (kind) {
      case 'chromium':
        observation = await require('./chromium.cjs').chromium(browser, workload, area, started);
        break;
      case 'firefox':
        observation = await require('./firefox.cjs').firefox(
          browser,
          driver,
          workload,
          area,
          started,
        );
        break;
      case 'safari':
        observation = await require('./safari.cjs').safari(
          browser,
          driver,
          workload,
          area,
          started,
        );
        break;
      default:
        throw new Error('unsupported browser collector');
    }
    writeNew(path.join(area, 'browser-targets.json'), {
      pid: observation.pid,
      processes: observation.processes,
      targets: observation.targets,
      version: observation.version,
    });
    emitControl('HUNIN_READY');
    const command = await commands.next();
    const { profile, report } = await capture(
      command.value,
      observation,
      preparedDriver,
      finalizeGate ? (name, value) => writeNew(path.join(area, name), value) : undefined,
      project,
    );
    if (profile && kind === 'chromium') {
      if (finalizeGate) {
        profile.profiles.forEach((entry, i) => seal(area, entry, `chromium-${i}.json`));
      }
    } else if (profile) {
      seal(area, profile, kind === 'firefox' ? 'gecko.json' : 'safari.json');
    }
    writeNew(path.join(area, 'browser-profile.json'), profile ?? { kind, notStarted: true });
    writeNew(path.join(area, 'browser-report.json'), report);
    if (finalizeGate) {
      emitControl('HUNIN_WORK_COMPLETE');
      const finish = await commands.next();
      if (!finish.done && !['HUNIN_EXIT', 'HUNIN_STOP'].includes(finish.value)) {
        throw new Error('invalid browser finalization command');
      }
    }
    if (report.applicationError) process.exitCode = 1;
  } finally {
    input.close();
    process.stdin.pause();
    if (observation) await observation.close();
  }
}

module.exports = { capture };

if (require.main === module) {
  main().catch((error) => {
    process.stderr.write(String(error.stack || error) + '\n');
    process.exitCode = 1;
  });
}
