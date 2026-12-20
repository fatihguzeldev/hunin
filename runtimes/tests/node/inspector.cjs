'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');

function capture(t, sdk, command = 'HUNIN_GO') {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'hunin-inspector-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const helper = path.join(dir, 'inspector.cjs');
  const preload = path.join(dir, 'observe.cjs');
  const workload = path.join(dir, sdk ? 'probe.mjs' : 'workload.cjs');
  const report = path.join(dir, 'report.json');
  fs.copyFileSync(require.resolve('../../helpers/node/inspector.cjs'), helper);
  fs.writeFileSync(
    preload,
    `
    const { Session } = require('node:inspector');
    const post = Session.prototype.post;
    Session.prototype.post = function (method, ...args) {
      if (method === 'Profiler.start' || method === 'Profiler.stop') console.log(method);
      return post.call(this, method, ...args);
    };`,
  );
  const args = ['--require', preload, helper, workload, path.join(dir, 'profile.json'), report];
  if (sdk) {
    fs.copyFileSync(require.resolve('../../sdk/javascript/hunin.mjs'), path.join(dir, 'hunin.mjs'));
    fs.writeFileSync(
      workload,
      `
      console.log('load');
      export async function run(h) { console.log('run'); h.mark('start'); return 42; }`,
    );
    args.push('--sdk-v1');
  } else {
    fs.writeFileSync(workload, "console.log('load'); exports.run = () => console.log('run');");
  }
  const result = spawnSync(process.execPath, args, {
    env: { ...process.env, HUNIN_CONTROL_TOKEN: 'test', HUNIN_FINALIZE_GATE: '0' },
    input: command + '\n',
    encoding: 'utf8',
    timeout: 10000,
  });
  assert.equal(result.status, 0, result.stderr);
  return {
    steps: result.stdout.trim().split(/\r?\n/),
    report: fs.existsSync(report) && JSON.parse(fs.readFileSync(report, 'utf8')),
  };
}

test('inspector starts after release and captures application loading', (t) => {
  const { steps } = capture(t, false);
  assert.deepEqual(steps, ['HUNIN_READY test', 'Profiler.start', 'load', 'run', 'Profiler.stop']);
  assert.deepEqual(capture(t, false, 'HUNIN_STOP').steps, ['HUNIN_READY test']);
});

test('inspector and sdk share the probe interval, excluding import and profile export', (t) => {
  const { steps, report } = capture(t, true);
  assert.deepEqual(steps, ['HUNIN_READY test', 'load', 'Profiler.start', 'run', 'Profiler.stop']);
  assert.equal(report.output.output, 42);
  assert.deepEqual(report.output.events[0].slice(0, 2), ['mark', 'start']);
  assert.equal(
    BigInt(report.output.duration_ns),
    BigInt(report.workEndNs) - BigInt(report.workStartNs),
  );
});
