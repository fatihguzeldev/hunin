'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const { test } = require('node:test');
const { capture } = require('../../helpers/browser/browser.cjs');
const { chromiumEndpoint, launchOptions, watchWorkers } = require(
  '../../helpers/browser/chromium.cjs',
);
const { firefox } = require('../../helpers/browser/firefox.cjs');
const { isWebDriverService, preparedScriptUrl } = require('../../helpers/browser/safari.cjs');
const { Rpc, workloadExpression } = require('../../helpers/browser/rpc.cjs');
const tools = require('../../helpers/browser/tools.cjs');
const webdriver = require('../../helpers/browser/webdriver.cjs');

test('browser acquisition brackets only the page command, even when output fails', async () => {
  const events = [];
  const observer = {
    start(payload) {
      assert.deepEqual(payload, { value: 4 });
      events.push('start');
    },
    run() {
      events.push('run');
      return { ok: true, startMs: 1.5, endMs: 3.75, value: 42 };
    },
    stop() {
      events.push('stop');
      return { kind: 'test' };
    },
  };
  const driver = {
    input() {
      events.push('input');
      return { value: 4 };
    },
    output(value) {
      events.push('output');
      assert.equal(value, 42);
      throw new Error('output failed');
    },
  };
  const skipped = await capture('HUNIN_STOP', observer, driver);
  assert.equal(skipped.profile, undefined);
  assert.equal(skipped.report.outcome, 'stopped_before_work');
  assert.deepEqual(events, []);
  const { profile, report } = await capture('HUNIN_GO', observer, driver);
  assert.deepEqual(events, ['input', 'start', 'run', 'stop', 'output']);
  assert.equal(profile.kind, 'test');
  assert.equal(report.workStartNs, '1500000');
  assert.equal(report.workEndNs, '3750000');
  assert.match(report.applicationError, /output failed/);
  events.length = 0;
  driver.input = () => {
    throw new Error('input failed');
  };
  const failed = await capture('HUNIN_GO', observer, driver);
  assert.deepEqual(events, []);
  assert.equal(failed.profile, undefined);
  assert.equal(failed.report.outcome, 'application_failed');
  assert.equal(failed.report.workStartNs, null);
  assert.equal(failed.report.workEndNs, null);
});

test('project setup runs only after release and failure never starts the profiler', async () => {
  const events = [];
  const observer = {
    evaluate() {
      events.push('bootstrap');
      throw new Error('invalid project script');
    },
    start() {
      events.push('start');
    },
  };
  const skipped = await capture('HUNIN_STOP', observer, null, null, 'source');
  assert.equal(skipped.report.outcome, 'stopped_before_work');
  assert.deepEqual(events, []);
  const { profile, report } = await capture('HUNIN_GO', observer, null, null, 'source');
  assert.deepEqual(events, ['bootstrap']);
  assert.equal(profile, undefined);
  assert.equal(report.outcome, 'application_failed');
  assert.match(report.applicationError, /invalid project script/);
  assert.equal(report.workStartNs, null);
  assert.equal(report.workEndNs, null);
});

test('page timing encloses the awaited work only and keeps sdk arguments', async () => {
  let ms = 12;
  const page = vm.createContext({
    performance: { now: () => ms },
    async run(input, schema) {
      await Promise.resolve();
      ms += 6;
      if (input.fail) throw new Error('rejected');
      return [input.value, schema];
    },
  });
  const success = await vm.runInContext(
    workloadExpression({ value: 42 }, '{"schema":"test"}'),
    page,
  );
  assert.equal(success.startMs, 12);
  assert.equal(success.endMs, 18);
  assert.equal(success.ok, true);
  assert.deepEqual(success.value, [42, '{"schema":"test"}']);
  ms = 100;
  const failure = await vm.runInContext(workloadExpression({ fail: true }), page);
  assert.equal(failure.startMs, 100);
  assert.equal(failure.endMs, 106);
  assert.equal(failure.ok, false);
  assert.match(failure.error, /rejected/);
});

test('safari delivers only the verified script bytes without interpreting html delimiters', async (t) => {
  const bytes = Buffer.from('globalThis.title = "</script> π";');
  const hash = require('node:crypto').createHash('sha256').update(bytes).digest('hex');
  t.mock.method(fs, 'readFileSync', () => bytes);
  const url = preparedScriptUrl('compiled.js', hash);
  assert.ok(!url.includes('</script>'));
  assert.deepEqual(Buffer.from(await (await fetch(url)).arrayBuffer()), bytes);
  bytes[0] ^= 1;
  assert.throws(() => preparedScriptUrl('compiled.js', hash), /binding changed/);
});

test('safari accepts only the two system webdriver listeners', (t) => {
  const service =
    'WebDriver.framework/Versions/A/XPCServices/com.apple.WebDriver.HTTPService.xpc/Contents/MacOS/com.apple.WebDriver.HTTPService';
  const original = `/System/Library/PrivateFrameworks/${service}`;
  const staged =
    `/System/Volumes/Preboot/Cryptexes/App/System/Library/StagedFrameworks/Safari/${service}`;
  let updated = false;
  t.mock.method(fs, 'realpathSync', (file) => {
    if (updated && file === original) throw Object.assign(new Error(), { code: 'ENOENT' });
    return file.replace('/System/Cryptexes/', '/System/Volumes/Preboot/Cryptexes/');
  });
  assert.equal(isWebDriverService(original), true);
  updated = true;
  assert.equal(isWebDriverService(staged), true);
  assert.equal(isWebDriverService(`/tmp/${service}`), false);
  assert.equal(isWebDriverService(staged + '.copy'), false);
});

test('only a complete browser endpoint finishes chromium startup', (t) => {
  let contents;
  t.mock.method(fs, 'readFileSync', () => {
    if (contents instanceof Error) throw contents;
    return contents;
  });
  for (const code of ['ENOENT', 'EBUSY']) {
    contents = Object.assign(new Error(code), { code });
    assert.equal(chromiumEndpoint('owned-port-file'), null);
  }
  contents = Object.assign(new Error('permanent access denial'), { code: 'EACCES' });
  assert.throws(() => chromiumEndpoint('owned-port-file'), /permanent access denial/);
  for (contents of ['waiting', '9223\n/devtools/browser/\n']) {
    assert.equal(chromiumEndpoint('owned-port-file'), null);
  }
  contents = '9223\n/devtools/browser/owned\n';
  assert.equal(chromiumEndpoint('owned-port-file'), 'ws://127.0.0.1:9223/devtools/browser/owned');
});

test('only drive and UNC paths lose the extended Windows prefix', () => {
  const win = (path) => tools.browserPath(path, 'win32');
  assert.equal(win(String.raw`\\?\C:\owned\profile`), String.raw`C:\owned\profile`);
  assert.equal(win(String.raw`\\?\UNC\server\share\profile`), String.raw`\\server\share\profile`);
  assert.equal(win(String.raw`C:\owned\profile`), String.raw`C:\owned\profile`);
  assert.equal(win(String.raw`\\?\GLOBALROOT\device`), String.raw`\\?\GLOBALROOT\device`);
});

test('chromium launches headless with platform-specific profile isolation', () => {
  for (const platform of ['win32', 'linux', 'darwin']) {
    const { args } = launchOptions('owned-profile', platform);
    assert.ok(args.includes('--headless=new'));
    assert.ok(args.includes('--user-data-dir=owned-profile'));
    assert.equal(
      args.includes('--disable-features=AutofillAiWalletPrivatePasses'),
      platform === 'win32',
    );
    assert.equal(args.includes('--use-mock-keychain'), platform === 'darwin');
    assert.equal(args.includes('--password-store=basic'), platform === 'linux');
    assert.equal(
      args.some((arg) => arg === '--no-sandbox' || arg === '--disable-setuid-sandbox'),
      false,
    );
  }
});

function fakeDriver(t) {
  const events = [];
  t.mock.method(tools, 'launch', () => ({
    child: {
      kill() {
        events.push('kill');
      },
      stdout: {
        destroy() {
          events.push('stdout');
        },
      },
      stderr: {
        destroy() {
          events.push('stderr');
        },
      },
      unref() {
        events.push('unref');
      },
    },
    diagnostics: () => 'owned driver',
  }));
  return events;
}

test('browser startup uses a single monotonic deadline', (t) => {
  let now = 0;
  t.mock.method(performance, 'now', () => now);
  const remaining = tools.startupBudget();
  now = 35000;
  assert.equal(remaining(), 25000);
  now = 60000;
  assert.throws(remaining, /startup deadline/);
});

test('firefox listener failure releases the driver before any session exists', async (t) => {
  const events = fakeDriver(t);
  t.mock.method(tools, 'until', () => Promise.reject(new Error('listener timeout')));
  await assert.rejects(
    firefox('browser', 'driver', 'workload', 'area', () => events.push('started')),
    /listener timeout/,
  );
  assert.deepEqual(events, ['kill', 'stdout', 'stderr', 'unref']);
});

for (const fail of [false, true]) {
  test(`firefox releases driver pipes after ${fail ? 'failed' : 'successful'} shutdown`, async (t) => {
    const events = fakeDriver(t);
    t.mock.method(tools, 'until', () => '1234');
    t.mock.method(webdriver, 'jsonRequest', (_base, method) => {
      if (method === 'DELETE') {
        events.push('delete');
        if (fail) throw new Error('shutdown control');
        return;
      }
      return {
        sessionId: 'owned',
        capabilities: { 'moz:profile': __filename, webSocketUrl: 'ws://127.0.0.1' },
      };
    });
    t.mock.method(Rpc, 'connect', () => ({
      close() {
        events.push('rpc.close');
      },
      call(method) {
        if (method === 'browsingContext.create') {
          events.push('context');
          return { context: 'owned' };
        }
        if (method === 'moz:profiler.start') events.push('arming');
        if (method === 'script.evaluate') return { result: { type: 'boolean', value: true } };
        if (method === 'moz:profiler.isActive') return { active: true };
        return {};
      },
    }));
    const observation = await firefox(
      'browser',
      'driver',
      __filename,
      __dirname,
      () => events.push('started'),
    );
    assert.deepEqual(events, ['context', 'started']);
    await observation.start(null);
    assert.deepEqual(events, ['context', 'started', 'arming']);
    events.length = 0;
    if (fail) await assert.rejects(observation.close(), /shutdown control/);
    else await observation.close();
    assert.deepEqual(events, ['rpc.close', 'delete', 'kill', 'stdout', 'stderr', 'unref']);
  });
}

test('chromium starts existing workers at work and new workers before resume', async () => {
  const calls = [];
  const rpc = {
    call(method, _, id) {
      if (method === 'Runtime.getIsolateId') return { id };
      if (method === 'Profiler.start') calls.push('start ' + id);
      if (method === 'Runtime.runIfWaitingForDebugger') calls.push('resume ' + id);
    },
  };
  const failures = [];
  const sessions = [];
  const workers = watchWorkers(rpc, sessions, failures, new Set());
  const attach = (id) =>
    rpc.attached({
      sessionId: id,
      waitingForDebugger: true,
      targetInfo: { targetId: id, type: 'worker' },
    });
  attach('before');
  await workers.ready();
  assert.deepEqual(calls, ['resume before']);
  await workers.start();
  attach('during');
  await workers.ready();
  await workers.stop();
  await attach('after');
  assert.deepEqual(calls, [
    'resume before',
    'start before',
    'start during',
    'resume during',
    'resume after',
  ]);
  assert.deepEqual(failures, []);
  assert.deepEqual(sessions.map((s) => s.ready), [true, true]);
});

test('chromium releases workers even when the session budget is exhausted', async () => {
  const sessions = Array(128).fill({});
  const calls = [];
  const rpc = {
    call(method, _, id) {
      calls.push([method, id]);
    },
  };
  const failures = [];
  const workers = watchWorkers(rpc, sessions, failures, new Set());
  for (const id of ['first', 'second']) {
    await rpc.attached({
      sessionId: id,
      waitingForDebugger: true,
      targetInfo: { targetId: id, type: 'worker' },
    });
  }
  assert.deepEqual(calls, [
    ['Runtime.runIfWaitingForDebugger', 'first'],
    ['Runtime.runIfWaitingForDebugger', 'second'],
  ]);
  assert.deepEqual(failures, ['worker source budget exceeded']);
  assert.deepEqual(await workers.ready(), []);
  assert.equal(sessions.length, 128);
});

test('partial worker setup releases the worker and preserves the failure', async () => {
  const calls = [];
  const rpc = {
    call(method) {
      calls.push(method);
      if (method === 'Runtime.enable') throw new Error('no worker');
    },
  };
  const sessions = [];
  const failures = [];
  const workers = watchWorkers(rpc, sessions, failures, new Set());
  rpc.attached({ sessionId: 'session', targetInfo: { targetId: 'target', type: 'worker' } });
  await workers.ready();
  assert.deepEqual(calls, ['Runtime.enable', 'Runtime.runIfWaitingForDebugger']);
  assert.deepEqual(failures, ['target: Error: no worker']);
  assert.equal(sessions[0].ready, undefined);
});

test('cdp identity events share one byte budget across sessions', async () => {
  const socket = new EventTarget();
  let closed = false;
  socket.close = () => closed = true;
  const rpc = new Rpc(socket);
  const data = JSON.stringify({
    method: 'Debugger.scriptParsed',
    params: { sourceMapURL: 'a'.repeat(1024 * 1024) },
  });
  for (let i = 0; i < 16; i++) socket.dispatchEvent(new MessageEvent('message', { data }));
  assert.equal(closed, true);
  assert.equal(rpc.scripts.length, 15);
  await assert.rejects(rpc.call('Profiler.stop'), /identity metadata/);
});
