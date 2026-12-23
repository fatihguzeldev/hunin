// One document is one producer. The endpoint is bound to this page's recording.
(() => {
  const context = crypto.randomUUID();
  let sequence = 0;
  globalThis.observe = (kind, name, value = null, unit = '', operation = '') => {
    const row = {
      context, sequence: ++sequence, kind, name, value, unit, operation,
      source_ms: performance.now(), origin_ms: performance.timeOrigin,
    };
    const request = new XMLHttpRequest();
    request.open('POST', './events', false);
    request.setRequestHeader('Content-Type', 'application/json');
    request.send(JSON.stringify(row));
    if (request.status !== 204) throw Error('Hunin receiver rejected the observation');
  };
})();
