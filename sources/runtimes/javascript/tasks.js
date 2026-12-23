// Dependencies and the private output URL are supplied by the runtime preload.
function collect(worker, pid, finish, runtime) {
  const context = 'worker-' + worker;
  const clock = 'performance.now/' + context;
  const operation = 'async-observation';
  let sequence = 0, dropped = 0, writing = false;
  function emit(kind, name, fields = {}) {
    if (writing) return;
    if (sequence >= 8192 && kind !== 'end') {
      dropped++;
      return;
    }
    writing = true;
    try {
      const row = {kind, name, sequence:++sequence, pid, runtime, context, producer:context,
        worker:String(worker), clock, source_ns:Math.round(performance.now()*1e6), ...fields};
      appendFileSync(output, JSON.stringify(row) + '\n');
    } catch {
      dropped++;
    } finally {
      writing = false;
    }
  }
  const key = id => context + '/async-' + id;
  const hooks = createHook({
    init(id, type, trigger) {
      const row = {resource_type:type, task:key(id)};
      if (trigger > 0) {
        row.links = [{from:{task:key(trigger)}, to:{task:key(id)},
          type:'async trigger', authority:'runtime async_hooks'}];
      }
      emit('event', 'async_init', row);
    },
    before(id) { emit('event', 'async_before', {task:key(id)}); },
    after(id) { emit('event', 'async_after', {task:key(id)}); },
    destroy(id) { emit('event', 'async_destroy', {task:key(id)}); },
    promiseResolve(id) { emit('event', 'promise_resolve', {task:key(id)}); },
  });
  emit('start', 'async_events', {operation, time_origin_ms:performance.timeOrigin});
  hooks.enable();
  if (runtime === 'node') {
    process.on('worker', child => {
      const id = String(child.threadId);
      emit('event', 'worker_created', {links:[{from:{worker:String(worker)}, to:{worker:id},
        type:'created worker', authority:'runtime worker event'}]});
      child.once('exit', code => emit('event', 'worker_exit', {child:id, code}));
    });
  }
  finish(() => {
    hooks.disable();
    emit('end', 'async_events', {operation, dropped, complete:dropped===0});
  });
}
