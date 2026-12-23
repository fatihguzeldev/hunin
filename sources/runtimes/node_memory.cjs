'use strict';
const fs = require('node:fs');
const inspector = require('node:inspector');
const { PerformanceObserver, performance } = require('node:perf_hooks');
const v8 = require('node:v8');
const { isMainThread } = require('node:worker_threads');

// Keep future provider fields selectable without inferring a unit by suffix.
function describe(name) {
  const bytes = ['total_heap_size', 'total_heap_size_executable', 'total_physical_size',
    'total_available_size', 'used_heap_size', 'heap_size_limit', 'malloced_memory',
    'peak_malloced_memory', 'external_memory', 'total_global_handles_size',
    'used_global_handles_size', 'total_allocated_bytes'];
  const count = ['number_of_native_contexts', 'number_of_detached_contexts'];
  const unit = bytes.includes(name) ? 'bytes' : count.includes(name) ? 'count'
    : name === 'does_zap_garbage' ? 'flag' : 'native';
  const quantity = name === 'total_allocated_bytes' ? 'cumulative' : 'gauge';
  const window = quantity === 'cumulative' ? 'since isolate creation'
    : name === 'peak_malloced_memory' ? 'reported peak' : 'snapshot';
  return {name, unit, quantity, window};
}

function collect() {
  const { HUNIN_STREAM: file, HUNIN_READY: ready, HUNIN_GO: go } = process.env;
  const deadline = performance.now() + Number(process.env.HUNIN_PREPARATION_MS);
  const session = new inspector.Session();
  const fields = Object.keys(v8.getHeapStatistics()).sort();
  const requested = JSON.parse(process.env.HUNIN_NODE_HEAP_FIELDS ?? 'null');
  const missing = requested?.filter(name => !fields.includes(name)) ?? [];
  const selected = requested ?? ['used_heap_size'];
  const inventory = {
    provider: 'node:v8.getHeapStatistics', node: process.version, v8: process.versions.v8,
    executable: process.execPath, fields: fields.map(describe), selected,
  };
  let sequence = 0;

  function emit(kind, name, value, unit, fields = {}) {
    const row = {
      kind, name, value, unit, pid: process.pid, sequence: ++sequence,
      scope: 'v8_main_isolate', source_ms: performance.now(), ...fields,
    };
    fs.appendFileSync(file, JSON.stringify(row) + '\n');
  }

  function heap() {
    const start = performance.now();
    const stats = v8.getHeapStatistics();
    const end = performance.now();
    for (const name of selected) {
      const value = stats[name];
      const timing = {begin_source_ms: start, source_ms: end, clock: 'performance.now'};
      if (!Number.isSafeInteger(value) || value < 0) {
        emit('event', 'heap_value_unavailable', null, '', {
          ...timing, native_field:name, complete:false,
          reason:'value missing or outside exact JavaScript integer range',
        });
        continue;
      }
      const {unit, quantity, window} = describe(name);
      emit(quantity === 'cumulative' ? 'metric' : 'gauge', name, value, unit, {
        ...timing, native_field:name, quantity, window, stats: requested ? undefined : stats,
      });
    }
  }

  function gc(entries) {
    for (const entry of entries) {
      emit('value', 'gc_duration', entry.duration, 'ms', {
        begin_source_ms: entry.startTime, detail: entry.detail,
      });
    }
  }

  const observer = new PerformanceObserver((list) => gc(list.getEntries()));
  // A --require preload must return only after readiness and release.
  // Never rely on an eventual asynchronous inspector callback for this.
  let notice = process.version;
  try {
    if (missing.length) throw Error('unavailable V8 heap field ' + missing[0]);
    session.connect();
    observer.observe({ entryTypes: ['gc'] });
    let armed = false;
    session.post('HeapProfiler.startSampling', {samplingInterval:32768}, error => {
      armed = !error;
    });
    if (!armed) throw Error('heap sampling not armed during preload');
  } catch (error) {
    observer.disconnect();
    session.disconnect();
    if (process.env.HUNIN_OPTIONAL !== 'node.memory') throw error;
    notice = missing.length ? '!node.memory unavailable V8 heap field ' + missing[0] + '\n'
      : '!node.memory heap sampling unavailable\n';
  }
  if (fs.existsSync(go)) throw Error('stale recording gate');
  fs.writeFileSync(ready,notice,{flag:'wx'});
  const delay = new Int32Array(new SharedArrayBuffer(4));
  for (;;) {
    if (!(performance.now() < deadline) || !fs.existsSync(ready)) throw Error('preparation expired');
    if (fs.existsSync(go) && fs.readFileSync(go,'utf8') === 'release') break;
    Atomics.wait(delay,0,0,2);
  }
  if (notice !== process.version) return;
  emit('event', 'heap_inventory', null, '', {inventory});
  heap();
  const timer = setInterval(heap, Number(process.env.HUNIN_INTERVAL_MS));
  timer.unref();
  // beforeExit listeners can schedule another turn. The exit hook must finish synchronously.
  process.once('exit', () => {
    let finished = false;
    clearInterval(timer);
    heap();
    gc(observer.takeRecords());
    observer.disconnect();
    session.post('HeapProfiler.stopSampling', {}, (failure, result) => {
      session.disconnect();
      if (failure) return;
      const pending = [[result.profile.head, []]];
      while (pending.length) {
        const [node, path] = pending.pop();
        const frame = node.callFrame;
        const stack = [...path, { ...frame, name: frame.functionName || null }];
        if (node.selfSize) {
          emit('sample', 'sampled_live_allocations', node.selfSize, 'bytes', {
            stack, node_id: node.id, interval_bytes: 32768,
          });
        }
        for (const child of node.children || []) pending.push([child, stack]);
      }
      emit('event', 'memory_end', null, '', { samples: result.profile.samples, complete: true });
      finished = true;
    });
    if (!finished) emit('event', 'memory_end', null, '', { complete: false });
  });
}

if (isMainThread) collect();
