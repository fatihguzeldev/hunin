'use strict';

const { AsyncLocalStorage } = require('node:async_hooks');
const { promiseHooks } = require('node:v8');
const { isPromise, isProxy } = require('node:util/types');
const { Server } = require('node:http');
const { createRequire } = require('node:module');
const { performance } = require('node:perf_hooks');

function field(object, key) {
  if (object == null || isProxy(object)) return;
  try {
    return Object.getOwnPropertyDescriptor(object, key)?.value;
  } catch {
    return;
  }
}

// Only label simple statements. Never search through string literals or comments for a relation.
function sqlOperation(query) {
  const text = typeof query === 'string' ? query : field(query, 'text');
  if (typeof text !== 'string') return 'other';
  const sql = text.slice(0, 4096).trimStart().toLowerCase().replace(/\s+/g, ' ');
  const verb =
    /^(select|update|insert|delete|begin|commit|rollback|savepoint|release|set|show|with)\b/.exec(
      sql,
    )?.[1];
  if (!verb) return 'other';
  const prefix =
    /^(?:select (?:[a-z0-9_.*, ]|"[a-z_][a-z0-9_]{0,62}")+? from|delete from|insert into|update) /
      .exec(sql);
  if (!prefix) return verb;
  const relation = /^(?:"([a-z_][a-z0-9_]{0,62})"|([a-z_][a-z0-9_]{0,62}))(?=\s|;|$)/.exec(
    sql.slice(prefix[0].length),
  );
  return relation ? verb + ' ' + (relation[1] || relation[2]) : verb;
}

// Count each interval once even when multiple clients are in flight.
function clientTime(calls) {
  const result = { timed_calls: 0, in_flight_ms: 0, pg_ms: 0, redis_ms: 0, overlap_ms: 0, peak: 0 };
  const events = [];
  for (const { at_ms, end_ms, driver } of calls) {
    if (end_ms === null) continue;
    result.timed_calls++;
    if (end_ms > at_ms) events.push([at_ms, 1, driver], [end_ms, -1, driver]);
  }
  events.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const pending = { pg: 0, redis: 0 };
  let last = 0;
  for (const [time, delta, driver] of events) {
    const elapsed = time - last;
    if (pending.pg) result.pg_ms += elapsed;
    if (pending.redis) result.redis_ms += elapsed;
    if (pending.pg + pending.redis > 0) result.in_flight_ms += elapsed;
    if (pending.pg + pending.redis > 1) result.overlap_ms += elapsed;
    pending[driver] += delta;
    result.peak = Math.max(result.peak, pending.pg + pending.redis);
    last = time;
  }
  return result;
}

module.exports = function observe(workloadPath) {
  const load = createRequire(workloadPath);
  const site = require('./callsite.cjs')(workloadPath);
  const context = new AsyncLocalStorage();
  const pending = new Set();
  const restore = [];
  const report = {
    coverage: { http: true, pg: false, redis: false },
    dropped_requests: 0,
    requests: [],
  };
  let remaining = 1500;

  function wrap(proto, key, instrument) {
    const prior = Object.getOwnPropertyDescriptor(proto, key);
    const wrapped = instrument(proto[key]);
    proto[key] = wrapped;
    restore.push(() => {
      if (proto[key] !== wrapped) return;
      if (prior) Object.defineProperty(proto, key, prior);
      else delete proto[key];
    });
  }

  // Attaching a then handler would consume unhandled rejections. Observe the
  // original promise instead, including settlements inside the driver method.
  // A continuation can be registered before its parent settles. Share only
  // attribution metadata, never a strong reference to the parent promise.
  const origins = new WeakMap();
  function origin(promise) {
    let source = origins.get(promise);
    if (!source) {
      source = {};
      origins.set(promise, source);
    }
    return source;
  }
  const continuations = new WeakMap();
  const stack = [];
  let current;
  let inDispatch;
  function complete({ active, call }, kind, time = performance.now()) {
    const end = time - active.start;
    if (call.end_ms !== null || end < call.at_ms || (!active.open && end > active.row.elapsed_ms)) {
      return;
    }
    call.end_ms = end;
    call.completion = kind;
  }
  const stop = promiseHooks.createHook({
    init(promise, parent) {
      if (parent && context.getStore()?.open) continuations.set(promise, origin(parent));
    },
    before(promise) {
      stack.push(current);
      const source = continuations.get(promise);
      current = source?.via;
      if (source?.entries) {
        current = source.entries.length === 1 ? source.entries[0] : undefined;
      }
    },
    after() {
      current = stack.pop();
    },
    settled(promise) {
      const entries = origins.get(promise)?.entries;
      if (inDispatch || entries) {
        const now = performance.now();
        inDispatch?.set(promise, now);
        if (entries) { for (const entry of entries) complete(entry, 'promise', now); }
      }
      if (!entries && current?.active.open && context.getStore() === current.active) {
        // This identifies the settlement chain, including the last input to a
        // join. It cannot enumerate all promises awaited by that join.
        origin(promise).via = current.indirect ? current : { ...current, indirect: true };
      }
    },
  });

  function dispatch(original, receiver, args, entry) {
    const index = typeof args[1] === 'function' ? 1 : 2;
    const callback = args[index];
    if (entry.call.driver === 'pg' && typeof callback === 'function') {
      args[index] = function (...values) {
        complete(entry, 'callback');
        // A pooled connection can invoke a late callback inside another request.
        // Keep the closed owner while observing, and leave disabled storage alone.
        if (!entry.active.open && !context.getStore()) return Reflect.apply(callback, this, values);
        const prior = current;
        current = entry;
        try {
          return context.run(entry.active, () => Reflect.apply(callback, this, values));
        } finally {
          current = prior;
        }
      };
    }
    const outer = inDispatch;
    inDispatch ??= new WeakMap();
    try {
      const result = Reflect.apply(original, receiver, args);
      if (isPromise(result)) {
        // Retries can return the same command promise.
        const entries = origin(result).entries ??= [];
        entries.push(entry);
        const settled = inDispatch.get(result);
        if (settled !== undefined) complete(entry, 'promise', settled);
      }
      return result;
    } catch (error) {
      complete(entry, 'throw');
      throw error;
    } finally {
      inDispatch = outer;
    }
  }

  function attach(driver, pkg, key, label) {
    try {
      const lib = load(pkg);
      const proto = (driver === 'pg' ? lib.Client : lib)?.prototype;
      if (typeof proto?.[key] !== 'function') return;
      wrap(proto, key, (original) =>
        function (...args) {
          const active = context.getStore();
          if (active?.open) {
            const row = active.row;
            row[driver]++;
            if (remaining > 0) {
              remaining--;
              const at_ms = performance.now() - active.start;
              const call = {
                id: row.calls.length + 1,
                at_ms,
                driver,
                operation: label(args[0]),
                end_ms: null,
                completion: null,
                site: site(),
                continued_from: current?.active === active && !current.indirect
                  ? current.call.id
                  : null,
                resumed_via: current?.active === active && current.indirect
                  ? current.call.id
                  : null,
              };
              row.calls.push(call);
              return dispatch(original, this, args, { active, call });
            } else row.dropped_calls++;
          }
          return Reflect.apply(original, this, args);
        });
      report.coverage[driver] = true;
    } catch { /* optional driver not available to this workload */ }
  }
  attach('pg', 'pg', 'query', sqlOperation);
  attach('redis', 'ioredis', 'sendCommand', (command) => {
    const name = field(command, 'name');
    return typeof name === 'string' && /^[a-z][a-z0-9_.-]{0,31}$/i.test(name)
      ? name.toLowerCase()
      : 'other';
  });

  wrap(Server.prototype, 'emit', (emit) =>
    function (event, ...args) {
      if (event !== 'request') return emit.call(this, event, ...args);
      if (report.requests.length === 64) {
        report.dropped_requests++;
        return context.run(null, () => emit.call(this, event, ...args));
      }
      const [req, res] = args;
      const row = {
        id: report.requests.length + 1,
        method: req.method?.slice(0, 16),
        route: null,
        status: null,
        elapsed_ms: null,
        complete: false,
        pg: 0,
        redis: 0,
        dropped_calls: 0,
        calls: [],
      };
      report.requests.push(row);
      const active = { row, start: performance.now(), open: true };
      const finish = () => end(true);
      const close = () => end(false);
      function end(complete) {
        active.open = false;
        pending.delete(close);
        res.off('finish', finish);
        res.off('close', close);
        row.elapsed_ms = performance.now() - active.start;
        row.complete = complete;
        if (complete) row.status = res.statusCode;
        const route = field(field(req, 'route'), 'path');
        if (typeof route === 'string' && route.length <= 256) row.route = route;
      }
      pending.add(close);
      res.once('finish', finish);
      res.once('close', close);
      return context.run(active, () => emit.call(this, event, ...args));
    });

  return function finish() {
    stop();
    for (const close of pending) close();
    for (const undo of restore) undo();
    context.disable();
    for (const row of report.requests) row.client_time = clientTime(row.calls);
    return report;
  };
};
