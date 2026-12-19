'use strict';

async function jsonRequest(base, method, route, body, timeout = 10000) {
  const response = await fetch(base + route, {
    method,
    headers: { 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(timeout),
  });
  const reader = response.body.getReader();
  const chunks = [];
  let bytes = 0;
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    bytes += value.byteLength;
    if (bytes > 16 * 1024 * 1024) {
      await reader.cancel();
      throw new Error('webdriver response exceeds limit');
    }
    chunks.push(value);
  }
  const text = Buffer.concat(chunks, bytes).toString('utf8');
  const result = JSON.parse(text);
  if (!response.ok || result.value?.error) throw new Error(JSON.stringify(result));
  return result.value;
}

async function discardSession(base, session) {
  if (!session) return;
  try {
    await jsonRequest(base, 'DELETE', `/session/${session.sessionId}`);
  } catch {
    // keep the original startup failure. the caller also terminates the driver.
  }
}

module.exports = { jsonRequest, discardSession };
