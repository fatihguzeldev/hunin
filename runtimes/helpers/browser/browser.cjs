'use strict';

const controlWrite = process.stdout.write.bind(process.stdout);
const controlToken = process.env.HUNIN_CONTROL_TOKEN;
const finalizeGate = process.env.HUNIN_FINALIZE_GATE === '1';
if (!controlToken) throw new Error('missing launch token');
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

async function main() {
  const [kind, browser, driver, workload, area] = process.argv.slice(2).map((value) =>
    browserPath(value)
  );
  for (const filename of [browser, workload, area]) {
    if (!path.isAbsolute(filename)) throw new Error('browser paths must be absolute');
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
    let outcome = 'stopped_before_work', output = null, applicationError = null;
    let workStartNs = null, workEndNs = null;
    if (!command.done && command.value === 'HUNIN_GO') {
      try {
        const payload = preparedDriver ? await preparedDriver.input() : null;
        const encoded = JSON.stringify(payload);
        if (Buffer.byteLength(encoded) > 4 * 1024 * 1024) {
          throw new Error('prepared browser input exceeds budget');
        }
        const result = await observation.run(payload);
        const start = Math.round(result.startMs * 1e6);
        const end = Math.round(result.endMs * 1e6);
        if (
          Number.isFinite(result.startMs) && Number.isFinite(result.endMs) &&
          Number.isSafeInteger(start) && Number.isSafeInteger(end) && start >= 0 && end >= start
        ) {
          workStartNs = String(start);
          workEndNs = String(end);
        }
        if (!result.ok) throw new Error(result.error);
        output = result.value;
        if (Buffer.byteLength(JSON.stringify(output)) > 4 * 1024 * 1024) {
          throw new Error('prepared browser output exceeds budget');
        }
        if (preparedDriver) output = await preparedDriver.output(output);
        outcome = 'completed';
      } catch (error) {
        outcome = 'application_failed';
        applicationError = String(error.stack || error);
      }
    }
    const profile = await observation.stop(
      finalizeGate ? (name, value) => writeNew(path.join(area, name), value) : undefined,
    );
    if (kind === 'chromium') {
      if (finalizeGate) {
        profile.profiles.forEach((entry, i) => seal(area, entry, `chromium-${i}.json`));
      }
    } else {
      seal(area, profile, kind === 'firefox' ? 'gecko.json' : 'safari.json');
    }
    writeNew(path.join(area, 'browser-profile.json'), profile);
    writeNew(path.join(area, 'browser-report.json'), {
      outcome,
      output,
      applicationError,
      runtime: observation.version,
      workStartNs,
      workEndNs,
      clock: 'page performance.now() around run through settlement; precision depends on browser',
    });
    if (finalizeGate) {
      emitControl('HUNIN_WORK_COMPLETE');
      const finish = await commands.next();
      if (!finish.done && !['HUNIN_EXIT', 'HUNIN_STOP'].includes(finish.value)) {
        throw new Error('invalid browser finalization command');
      }
    }
    if (applicationError) process.exitCode = 1;
  } finally {
    input.close();
    process.stdin.pause();
    if (observation) await observation.close();
  }
}

main().catch((error) => {
  process.stderr.write(String(error.stack || error) + '\n');
  process.exitCode = 1;
});
