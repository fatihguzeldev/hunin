'use strict';

const path = require('node:path');
const { fileURLToPath } = require('node:url');
const { runInNewContext } = require('node:vm');

// keep v8's await frames without invoking or changing the application's stack formatter.
const frames = runInNewContext(`
  Error.stackTraceLimit = 32;
  Error.prepareStackTrace = (_, sites) => sites;
  () => new Error().stack;
`);
const helpers = new Set(
  ['callsite.cjs', 'requests.cjs', 'inspector.cjs'].map((name) => path.join(__dirname, name)),
);

module.exports = function callsite(workloadPath) {
  const root = path.dirname(workloadPath);
  return () => {
    try {
      for (const frame of frames()) {
        let file = frame.getFileName();
        if (!file || frame.isEval() || /[?#]/.test(file)) continue;
        if (file.startsWith('file:')) file = fileURLToPath(file);
        if (!path.isAbsolute(file) || helpers.has(file)) continue;
        const name = path.relative(root, file).split(path.sep).join('/');
        if (!/^[a-zA-Z0-9_@./ -]+$/.test(name) || name.startsWith('/')) continue;
        if (/(^|\/)(\.\.|node_modules)(\/|$)/i.test(name)) continue;
        const line = frame.getLineNumber();
        const column = frame.getColumnNumber();
        if (!(line > 0 && column > 0)) continue;
        const location = name + ':' + line + ':' + column;
        if (location.length <= 160) return location;
      }
    } catch { /* stack evidence is optional */ }
    return null;
  };
};
