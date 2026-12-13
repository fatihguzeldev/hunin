// A recorder belongs to one invocation. No transport or clock read per counter update.
export function createRecorder(now = () => Math.round(performance.now() * 1e6)) {
  const events = [];
  const counters = new Map();
  let dropped = 0;
  let open = 0;
  const origin = now();
  const elapsed = () => now() - origin;

  function add(kind, name, value, unit) {
    if (typeof name !== 'string' || !name.trim() || name.length > 128 ||
        typeof unit !== 'string' || !unit.trim() || unit.length > 32 ||
        !Number.isFinite(value)) throw new TypeError('invalid Hunin measurement');
    if (events.length >= 1024) { dropped++; return; }
    const row = [kind, name, value, unit];
    events.push(row);
    return row;
  }
  const hunin = {
    measure(name, value, unit = '1') { add('measure', name, value, unit); },
    mark(name) { add('mark', name, elapsed(), 'ns'); },
    counter(name, delta = 1) {
      const row = counters.get(name);
      if (!Number.isSafeInteger(delta) || !Number.isSafeInteger((row?.[2] ?? 0) + delta))
        throw new RangeError('counter must be a safe integer');
      if (row) { row[2] += delta; return; }
      const first = add('counter', name, delta, 'count');
      if (first) counters.set(name, first);
    },
    span(name) {
      const start = now();
      open++;
      let ended = false;
      return () => {
        if (ended) throw new Error('span already ended');
        ended = true;
        open--;
        add('span', name, now() - start, 'ns');
      };
    },
  };
  return { hunin, finish(output) {
    return {version: 1, duration_ns: elapsed(), dropped: dropped + open, events, output: output ?? null};
  }};
}
