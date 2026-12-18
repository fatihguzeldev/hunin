// only own data properties are allowed. copy before encoding so getters, toJSON
// and changes made after record() cannot change the reported values.
function customRecorder(declarations) {
  const status = Object.create(null);
  const many = new Set();
  for (const line of declarations.split('\n')) {
    if (!line) continue;
    const name = line.slice(1);
    status[name] = {retained: 0, dropped: 0, complete: false};
    if (line[0] === '+') many.add(name);
  }
  const rows = [];
  const utf8 = new TextEncoder();
  let remaining = 960 * 1024;
  let invalid = false, finished = false;
  function fail() { invalid = true; return false; }
  function snapshot(root) {
    let budget = 65536;
    function charge(n) {
      budget -= n;
      if (budget < 0) throw new RangeError();
    }
    function text(s) {
      if (s.length > budget || /[\uD800-\uDFFF]/u.test(s)) throw new TypeError();
      charge(utf8.encode(JSON.stringify(s)).length);
    }
    function copy(value, depth) {
      if (typeof value === 'string') { text(value); return value; }
      if (value === null || typeof value === 'boolean' ||
          (Number.isFinite(value) && (!Number.isInteger(value) || Number.isSafeInteger(value)))) {
        charge(JSON.stringify(value).length);
        return value;
      }
      if (typeof value !== 'object' || depth > 8) throw new TypeError();
      const array = Array.isArray(value);
      if (!array && ![null, Object.prototype].includes(Object.getPrototypeOf(value))) throw new TypeError();
      charge(2);
      const result = array ? [] : Object.create(null);
      let count = 0;
      if (array && value.length > 32768) throw new RangeError();
      for (const key of Reflect.ownKeys(value)) {
        if (array && key === 'length') continue;
        const d = Object.getOwnPropertyDescriptor(value, key);
        if (typeof key !== 'string' || !d.enumerable || !('value' in d) ||
            (array && key !== String(count))) throw new TypeError();
        if (count++) charge(1);
        if (!array) { text(key); charge(1); }
        result[key] = copy(d.value, depth + 1);
      }
      if (array && count !== value.length) throw new TypeError();
      return result;
    }
    if (!root || typeof root !== 'object' || Array.isArray(root)) throw new TypeError();
    const data = copy(root, 1);
    return [data, 65536 - budget];
  }
  return {
    record(name, payload) {
      if (finished || invalid) return false;
      const s = typeof name === 'string' && status[name];
      if (!s || s.complete || (!many.has(name) && s.dropped)) return fail();
      try {
        const [data, size] = snapshot(payload);
        const bytes = size + utf8.encode(JSON.stringify(name)).length + 4;
        if (rows.length === 256 || bytes > remaining) {
          if (!Number.isSafeInteger(++s.dropped)) return fail();
          return false;
        }
        remaining -= bytes;
        rows.push([name, data]);
        s.retained++;
        s.complete = !many.has(name);
        return true;
      } catch { return fail(); }
    },
    complete(name) {
      if (finished || invalid) return false;
      if (!many.has(name) || status[name].complete) return fail();
      return status[name].complete = true;
    },
    seal(report) {
      finished = true;
      if (invalid) report.custom = null;
      else if (declarations) report.custom = {rows, status};
      return report;
    }
  };
}

// a recorder belongs to one invocation. no transport or clock read per counter update.
export function createRecorder(now = () => Math.round(performance.now() * 1e6), declarations = "") {
  const custom = customRecorder(declarations);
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
    record: custom.record, complete: custom.complete,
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
    return custom.seal({version: 1, duration_ns: elapsed(), dropped: dropped + open, events, output: output ?? null});
  }};
}
