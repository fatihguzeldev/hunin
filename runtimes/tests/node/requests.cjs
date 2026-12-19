'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const observe = require('../../helpers/node/requests.cjs');

test('an inherited http setting cannot enable an unstaged observer', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'hunin-inspector-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const helper = path.join(dir, 'inspector.cjs');
  const workload = path.join(dir, 'workload.cjs');
  const report = path.join(dir, 'report.json');
  fs.copyFileSync(require.resolve('../../helpers/node/inspector.cjs'), helper);
  fs.writeFileSync(workload, 'exports.run = () => 42;');
  const args = [helper, workload, path.join(dir, 'profile.json'), report];
  const result = spawnSync(process.execPath, args, {
    env: { ...process.env, HUNIN_CONTROL_TOKEN: 'test', HUNIN_HTTP_REQUESTS: '1' },
    input: 'HUNIN_GO\nHUNIN_EXIT\n',
    timeout: 10000,
  });
  const outcome = JSON.parse(fs.readFileSync(report, 'utf8'));
  assert.equal(result.status, 0, outcome.applicationError);
  assert.equal(outcome.output, 42);
  assert.equal(outcome.http, undefined);
});

function setup(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'hunin-requests-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const modules = path.join(dir, 'node_modules');
  fs.mkdirSync(modules);
  fs.writeFileSync(
    path.join(modules, 'pg.js'),
    `
    exports.Client = class {
      query(q, cb) {
        if (q?.defer) return q.defer(cb);
        if (cb) return cb.call(this, q) ?? this;
        if (q === null) throw Error('query');
        if (q === 1) return Promise.resolve(1);
        return q?.promise ?? this;
      }
    };`,
  );
  fs.writeFileSync(
    path.join(modules, 'ioredis.js'),
    'module.exports = class {sendCommand(cmd){return cmd.promise??cmd}}',
  );
  const pg = new (require(path.join(modules, 'pg')).Client)();
  const redis = new (require(path.join(modules, 'ioredis')))();
  const original = [http.Server.prototype.emit, pg.query, redis.sendCommand];
  const finish = observe(path.join(dir, 'workload.cjs'));
  t.after(finish);
  return { pg, redis, finish, original };
}

test('overlapping request scopes retain dispatch identity and exclude other work', async (t) => {
  const { pg, redis, finish, original } = setup(t);
  const gate = Promise.withResolvers();
  const server = http.createServer(async (req, res) => {
    req.route = { path: req.url.startsWith('/a') ? '/a/:id' : '/b' };
    if (req.route.path === '/a/:id') {
      const q = { text: 'select "c0".* from "cart" as "c0" where id = $1', values: ['private'] };
      assert.equal(pg.query(q, (value) => assert.equal(value, q)), pg);
      await gate.promise;
      pg.query("select 'from private' as v");
      res.statusCode = 201;
      res.end();
      setImmediate(() => pg.query('select * from private'));
    } else {
      const command = { name: 'GET', args: ['private'] };
      assert.equal(redis.sendCommand(command), command);
      res.end();
      gate.resolve();
    }
  });
  t.after(() => server.close());
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const base = 'http://127.0.0.1:' + server.address().port;
  const a = fetch(base + '/a/private?user=private', { method: 'POST' });
  await new Promise((resolve) => server.once('request', resolve));
  pg.query('select * from private');
  await Promise.all([a, fetch(base + '/b')]);
  await new Promise((resolve) => setImmediate(resolve));
  const report = finish();
  assert.deepEqual([http.Server.prototype.emit, pg.query, redis.sendCommand], original);
  assert.deepEqual(report.coverage, { http: true, pg: true, redis: true });
  assert.deepEqual(report.requests.map((r) => [r.id, r.method, r.route, r.status, r.pg, r.redis]), [
    [1, 'POST', '/a/:id', 201, 2, 0],
    [2, 'GET', '/b', 200, 0, 1],
  ]);
  assert.deepEqual(report.requests.flatMap((r) => r.calls.map((c) => c.operation)), [
    'select cart',
    'select',
    'get',
  ]);
  assert(
    report.requests.every((r) =>
      r.complete && r.calls.every((c) => c.at_ms >= 0 && c.at_ms <= r.elapsed_ms)
    ),
  );
  assert(!JSON.stringify(report).includes('private'));
});

test('global budgets preserve totals and unfinished requests do not keep collecting', (t) => {
  const { pg, finish } = setup(t);
  const server = http.createServer((req, res) => {
    for (let i = 0; i < 25; i++) pg.query('update "cart" set id=$1');
    if (req.finish) res.emit('finish');
  });
  const open = new EventEmitter();
  server.emit('request', { method: 'POST' }, open);
  for (let i = 0; i < 66; i++) {
    server.emit('request', { method: 'POST', finish: true }, new EventEmitter());
  }
  const report = finish();
  assert.equal(report.requests.length, 64);
  assert.equal(report.dropped_requests, 3);
  assert.equal(report.requests.flatMap((r) => r.calls).length, 1500);
  assert.equal(report.requests.reduce((n, r) => n + r.dropped_calls, 0), 100);
  assert(report.requests.every((r) => r.pg === 25));
  open.emit('finish');
  assert.equal(report.requests[0].complete, false);
  assert.equal(report.requests[0].status, null);
  assert.equal(open.listenerCount('close'), 0);
});

test('operation labels skip accessors, quoted text and long whitespace', (t) => {
  const { pg, redis, finish } = setup(t);
  let reads = 0;
  const server = http.createServer((_req, res) => {
    pg.query(
      new Proxy({ text: 'select * from private' }, {
        getOwnPropertyDescriptor() {
          reads++;
          pg.query('select 1');
        },
      }),
    );
    pg.query({
      get text() {
        reads++;
        return 'select * from private';
      },
    });
    redis.sendCommand({
      get name() {
        reads++;
        return 'private';
      },
    });
    pg.query('select "a from private alias" from "cart"');
    pg.query('select' + ' '.repeat(3000) + '1');
    pg.query('select\n"c0".*  from\t"cart" as "c0"');
    res.emit('close');
  });
  server.emit('request', {
    method: 'GET',
    get route() {
      reads++;
      return undefined;
    },
  }, new EventEmitter());
  const row = finish().requests[0];
  assert.equal(reads, 0);
  assert.equal(row.complete, false);
  assert.deepEqual(row.calls.map((c) => c.operation), [
    'other',
    'other',
    'other',
    'select',
    'select',
    'select cart',
  ]);
});

test('times observed completions without changing what the driver returns or throws', async (t) => {
  const { pg, redis, finish } = setup(t);
  const done = Promise.withResolvers();
  const one = Promise.withResolvers();
  const late = Promise.withResolvers();
  const rejected = Promise.withResolvers();
  const server = http.createServer(async (_req, res) => {
    try {
      const first = pg.query({ promise: one.promise });
      assert.equal(first, one.promise);
      const other = redis.sendCommand({ name: 'get', promise: rejected.promise });
      assert.equal(other, rejected.promise);
      rejected.reject(Error('failed'));
      await assert.rejects(other, /failed/);
      one.resolve(3);
      assert.equal(await first, 3);
      assert.equal(
        pg.query('select 1', function (q) {
          assert.equal(this, pg);
          assert.equal(q, 'select 1');
          return 42;
        }),
        42,
      );
      assert.throws(() => pg.query(null), /query/);
      assert.equal(await pg.query(1), 1);
      pg.query({ promise: late.promise });
      pg.query('select 2');
      res.emit('finish');
      late.resolve();
      done.resolve();
    } catch (error) {
      done.reject(error);
    }
  });
  server.emit('request', { method: 'GET' }, new EventEmitter());
  await done.promise;
  const row = finish().requests[0];
  assert.deepEqual(row.calls.map((c) => c.completion), [
    'promise',
    'promise',
    'callback',
    'throw',
    'promise',
    null,
    null,
  ]);
  for (const call of row.calls.slice(0, 5)) {
    assert(call.at_ms <= call.end_ms && call.end_ms <= row.elapsed_ms);
  }
  assert(row.calls[0].end_ms >= row.calls[1].end_ms);
  const timing = row.client_time;
  assert.equal(timing.timed_calls, 5);
  assert.equal(timing.peak, 2);
  assert.equal(timing.pg_ms, timing.in_flight_ms);
  const second = row.calls[1];
  assert.equal(timing.redis_ms, second.end_ms - second.at_ms);
  assert.equal(timing.overlap_ms, timing.redis_ms);
  assert(timing.in_flight_ms <= row.elapsed_ms);
  assert(row.calls.slice(5).every((c) => c.end_ms === null));
});

test('links direct continuations and keeps siblings and fan-in distinct', async (t) => {
  const { pg, redis, finish } = setup(t);
  const done = Promise.withResolvers();
  const server = http.createServer(async (_req, res) => {
    try {
      await pg.query(1);
      const p = pg.query(1);
      const q = redis.sendCommand({
        name: 'get',
        promise: new Promise((resolve) => setImmediate(resolve)),
      });
      await Promise.all([p, q]);
      pg.query('select 1', () => {
        pg.query(1);
      });
      await pg.query(1).then(() => pg.query(1));
      res.emit('finish');
      done.resolve();
    } catch (error) {
      done.reject(error);
    }
  });
  server.emit('request', { method: 'GET' }, new EventEmitter());
  await done.promise;
  const calls = finish().requests[0].calls;
  assert.deepEqual(calls.map((c) => c.id), [1, 2, 3, 4, 5, 6, 7]);
  assert.deepEqual(calls.map((c) => c.continued_from), [null, 1, 1, null, 4, null, 6]);
});

test('distinguishes settlement through wrappers from a direct continuation', async (t) => {
  const { pg, finish } = setup(t);
  const done = Promise.withResolvers();
  const server = http.createServer(async (_req, res) => {
    try {
      const wrapped = async () =>
        await new Promise((resolve) => {
          pg.query('select 1', () => resolve(42));
        });
      assert.equal(await wrapped(), 42);
      const slow = Promise.withResolvers();
      const a = pg.query({ promise: slow.promise });
      const b = pg.query(1);
      setImmediate(slow.resolve);
      await Promise.all([a, b]);
      pg.query(1);
      res.emit('finish');
      done.resolve();
    } catch (error) {
      done.reject(error);
    }
  });
  server.emit('request', { method: 'GET' }, new EventEmitter());
  await done.promise;
  const calls = finish().requests[0].calls;
  assert.deepEqual(calls.map((c) => c.continued_from), [null, null, null, null]);
  // the last input settled the join. it is not the join's only dependency.
  assert.deepEqual(calls.map((c) => c.resumed_via), [null, 1, 1, 2]);
});

test('a late callback cannot charge follow-up work to another request', (t) => {
  const { pg, finish } = setup(t);
  let resume;
  const server = http.createServer((req, res) => {
    if (req.first) {
      pg.query({
        text: 'select * from a',
        defer(cb) {
          resume = cb;
        },
      }, () => pg.query('select * from late'));
    } else {
      resume();
      pg.query('select * from b');
    }
    res.emit('finish');
  });
  for (const first of [true, false]) {
    server.emit('request', { method: 'GET', first }, new EventEmitter());
  }
  const rows = finish().requests;
  assert.deepEqual(rows.map((r) => r.calls.map((c) => c.operation)), [['select a'], ['select b']]);
  assert.equal(rows[0].calls[0].end_ms, null);
});

test('nested dispatches use the actual settlement instant even when returning after finish', (t) => {
  const { pg, finish } = setup(t);
  const server = http.createServer((_req, res) => {
    const promise = pg.query({
      defer() {
        const nested = pg.query(1);
        pg.query({ promise: nested });
        res.emit('finish');
        return nested;
      },
    });
    assert(promise instanceof Promise);
  });
  server.emit('request', { method: 'GET' }, new EventEmitter());
  const [outer, inner, reused] = finish().requests[0].calls;
  assert.equal(outer.completion, 'promise');
  assert.equal(outer.end_ms, inner.end_ms);
  assert.equal(reused.end_ms, null);
});

test('callback forwarding ignores a shadowed apply property', (t) => {
  const { pg } = setup(t);
  const callback = () => 42;
  callback.apply = undefined;
  const server = http.createServer((_req, res) => {
    assert.equal(pg.query('select 1', callback), 42);
    res.emit('finish');
  });
  server.emit('request', { method: 'GET' }, new EventEmitter());
});
