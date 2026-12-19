'use strict';

const { spawn } = require('node:child_process');
const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function launch(executable, args, area) {
  const child = spawn(executable, args, {
    cwd: area,
    env: { ...process.env, TMPDIR: area, TMP: area, TEMP: area },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let error = '';
  let failed;
  child.on('error', (value) => {
    failed = value;
  });
  for (const output of [child.stdout, child.stderr]) {
    output.on('data', (chunk) => {
      if (error.length < 65536) error += String(chunk).slice(0, 65536 - error.length);
    });
  }
  return {
    child,
    check() {
      if (failed) throw failed;
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new Error(`browser tool exited ${child.exitCode ?? child.signalCode}: ${error}`);
      }
    },
    diagnostics: () => error,
  };
}

function abortOwnedTool(tool) {
  tool.child.kill();
  tool.child.stdout.destroy();
  tool.child.stderr.destroy();
  tool.child.unref();
}

function startupBudget() {
  const end = performance.now() + 60000;
  return () => {
    const remaining = Math.ceil(end - performance.now());
    if (remaining <= 0) throw new Error('browser startup deadline exceeded');
    return remaining;
  };
}

async function until(action, process, label, timeout = 10000) {
  const end = performance.now() + timeout;
  while (performance.now() < end) {
    process.check();
    const result = await action();
    if (result) return result;
    await pause(20);
  }
  throw new Error(`${label} deadline: ${process.diagnostics()}`);
}

function browserPath(filename, platform = process.platform) {
  if (platform !== 'win32') return filename;
  if (filename.startsWith('\\\\?\\UNC\\')) return '\\\\' + filename.slice(8);
  return /^\\\\\?\\[A-Za-z]:\\/.test(filename) ? filename.slice(4) : filename;
}

module.exports = { launch, abortOwnedTool, startupBudget, until, browserPath };
