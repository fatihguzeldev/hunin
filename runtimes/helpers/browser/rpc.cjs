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
    socket.addEventListener('message', (event) => {
      if (typeof event.data !== 'string' || Buffer.byteLength(event.data) > maxMessageBytes) {
        socket.close();
        return;
      }
      let message;
      try {
        message = JSON.parse(event.data);
      } catch {
        socket.close();
        return;
      }
      if (message.method === 'Runtime.executionContextCreated') {
        if (this.contexts.length >= 4096) {
          socket.close();
          return;
        }
        this.contexts.push({ ...message.params.context, sessionId: message.sessionId });
      }
      if (message.method === 'Debugger.scriptParsed') {
        if (this.scripts.length >= 4096) {
          socket.close();
          return;
        }
        this.scripts.push({ ...message.params, sessionId: message.sessionId });
      }
      if (message.method === 'Target.attachedToTarget') {
        this.attached?.(message.params, message.sessionId);
      }
      const pending = this.pending.get(message.id);
      if (!pending) return;
      this.pending.delete(message.id);
      clearTimeout(pending.timer);
      if (message.error || message.type === 'error') {
        pending.reject(new Error(JSON.stringify(message)));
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
  static async connect(url) {
    const parsed = new URL(url);
    if (
      parsed.protocol !== 'ws:' || !['127.0.0.1', 'localhost', '[::1]'].includes(parsed.hostname)
    ) throw new Error('browser diagnostic socket must be loopback');
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        socket.close();
        reject(new Error('diagnostic connection deadline'));
      }, 10000);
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
  call(method, params = {}, sessionId) {
    if (this.pending.size >= 64) return Promise.reject(new Error('too many diagnostic commands'));
    const id = ++this.sequence;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`${method} deadline exceeded`));
      }, 10000);
      this.pending.set(id, { resolve, reject, timer });
      this.socket.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
  }
  close() {
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(new Error('owned diagnostic connection closed'));
    }
    this.pending.clear();
    this.socket.close();
  }
}

function workloadExpression(input) {
  const contract = process.env.HUNIN_RECORDS;
  return `globalThis.run(JSON.parse(${JSON.stringify(JSON.stringify(input))})${
    contract ? ',' + JSON.stringify(contract) : ''
  })`;
}

module.exports = { maxMessageBytes, Rpc, workloadExpression };
