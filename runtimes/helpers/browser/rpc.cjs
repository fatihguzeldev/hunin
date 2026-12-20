'use strict';

const maxMessageBytes = 16 * 1024 * 1024;

class Rpc {
  constructor(socket) {
    this.socket = socket;
    this.sequence = 0;
    this.pending = new Map();
    this.scripts = [];
    this.attached = null;
    this.contexts = [];
    let identityBytes = 0;
    const fail = (reason) => {
      this.failure = new Error(reason);
      this.close();
    };
    socket.addEventListener('message', (event) => {
      if (this.failure) return;
      if (typeof event.data !== 'string') return fail('expected a browser diagnostic text frame');
      const size = Buffer.byteLength(event.data);
      if (size > maxMessageBytes) return fail('browser diagnostic response exceeds 16 MiB');
      let message;
      try {
        message = JSON.parse(event.data);
      } catch {
        return fail('invalid browser diagnostic response');
      }
      const pending = this.pending.get(message.id);
      // bound retained identity messages across the capture. profiler.stop
      // responses have a separate per-target ceiling and are released on save.
      if (
        message.method === 'Runtime.executionContextCreated' ||
        message.method === 'Debugger.scriptParsed' ||
        message.method === 'Target.attachedToTarget' ||
        pending?.method === 'Page.getFrameTree'
      ) {
        identityBytes += size;
        if (identityBytes > maxMessageBytes) {
          return fail('browser identity metadata exceeds 16 MiB');
        }
      }
      if (message.method === 'Runtime.executionContextCreated') {
        if (this.contexts.length >= 4096) {
          return fail('browser identity count exceeds budget');
        }
        this.contexts.push({ ...message.params.context, sessionId: message.sessionId });
      }
      if (message.method === 'Debugger.scriptParsed') {
        if (this.scripts.length >= 4096) {
          return fail('browser identity count exceeds budget');
        }
        this.scripts.push({ ...message.params, sessionId: message.sessionId });
      }
      if (message.method === 'Target.attachedToTarget') {
        this.attached?.(message.params, message.sessionId);
      }
      if (!pending) return;
      this.pending.delete(message.id);
      clearTimeout(pending.timer);
      if (message.error || message.type === 'error') {
        pending.reject(new Error(JSON.stringify(message).slice(0, 4096)));
      } else pending.resolve(message.result);
    });
    socket.addEventListener('close', () => {
      for (const entry of this.pending.values()) {
        clearTimeout(entry.timer);
        entry.reject(new Error('browser diagnostic connection closed'));
      }
      this.pending.clear();
    });
  }
  static async connect(url, timeout = 10000) {
    const parsed = new URL(url);
    if (
      parsed.protocol !== 'ws:' || !['127.0.0.1', 'localhost', '[::1]'].includes(parsed.hostname)
    ) throw new Error('browser diagnostic socket must be loopback');
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        socket.close();
        reject(new Error('diagnostic connection deadline'));
      }, timeout);
      socket.addEventListener('open', () => {
        clearTimeout(timer);
        resolve();
      }, { once: true });
      socket.addEventListener('error', () => {
        clearTimeout(timer);
        reject(new Error('diagnostic connection failed'));
      }, { once: true });
    });
    return new Rpc(socket);
  }
  call(method, params = {}, sessionId, timeout = 10000) {
    if (this.failure) return Promise.reject(this.failure);
    if (this.pending.size >= 64) return Promise.reject(new Error('too many diagnostic commands'));
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`${method} deadline exceeded`));
      }, timeout);
      this.pending.set(id, { method, resolve, reject, timer });
      this.socket.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
  }
  close() {
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(this.failure ?? new Error('owned diagnostic connection closed'));
    }
    this.pending.clear();
    this.socket.close();
  }
}

// run inside the page so transport and driver work never enter the elapsed time.
async function measure(...args) {
  const now = globalThis.performance.now.bind(globalThis.performance);
  const startMs = now();
  try {
    const value = await globalThis.run(...args);
    return { startMs, endMs: now(), ok: true, value };
  } catch (error) {
    return { startMs, endMs: now(), ok: false, error: String(error?.stack || error) };
  }
}

function workloadExpression(input, contract = process.env.HUNIN_RECORDS) {
  return `(${measure})(JSON.parse(${JSON.stringify(JSON.stringify(input))})${
    contract ? ',' + JSON.stringify(contract) : ''
  })`;
}

module.exports = { maxMessageBytes, Rpc, workloadExpression };
