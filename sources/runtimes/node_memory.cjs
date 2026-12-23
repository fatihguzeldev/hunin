'use strict';
const fs = require('node:fs');
const inspector = require('node:inspector');
const { PerformanceObserver, performance } = require('node:perf_hooks');
const v8 = require('node:v8');
const { isMainThread } = require('node:worker_threads');

function collect() {
  const { HUNIN_STREAM: file, HUNIN_READY: ready, HUNIN_GO: go } = process.env;
  const deadline = performance.now() + Number(process.env.HUNIN_PREPARATION_MS);
  const session = new inspector.Session();
  let finished = false;
  let sequence = 0;

  function emit(kind, name, value, unit, fields = {}) {
    const row = {
      kind, name, value, unit, pid: process.pid, sequence: ++sequence,
      scope: 'v8_main_isolate', source_ms: performance.now(), ...fields,
    };
    fs.appendFileSync(file, JSON.stringify(row) + '\n');
  }

  function heap() {
    const stats = v8.getHeapStatistics();
    emit('gauge', 'used_heap_size', stats.used_heap_size, 'bytes', { stats });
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
    notice = '!node.memory heap sampling unavailable\n';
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
  heap();
  const timer = setInterval(heap, Number(process.env.HUNIN_INTERVAL_MS));
  timer.unref();
  process.once('beforeExit', () => {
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
  });
  process.once('exit', () => {
    if (!finished) emit('event', 'memory_end', null, '', { complete: false });
  });
}

if (isMainThread) collect();
