// A page, frame or worker keeps its identity across independent observations.
(() => {
  const slot = Symbol.for('hunin.browser.context');
  const context = globalThis[slot] ??= crypto.randomUUID();
  const context_kind = typeof document === 'undefined' ? 'worker' : top === globalThis ? 'page' : 'frame';
  const seq = Symbol.for('hunin.browser.sequence');
  globalThis[seq] ??= 0;
  globalThis.observe = (kind, name, value = null, unit = '', operation = '', { fields, links, task } = {}) => {
    const row = {
      context, context_kind, sequence: ++globalThis[seq], kind, name, value, unit, operation,
      fields, links, task,
      source_ms: performance.now(), origin_ms: performance.timeOrigin,
    };
    const request = new XMLHttpRequest();
    request.open('POST', './events', false);
    request.setRequestHeader('Content-Type', 'application/json');
    request.send(JSON.stringify(row));
    if (request.status !== 204) throw Error('Hunin receiver rejected the observation');
  };
})();
