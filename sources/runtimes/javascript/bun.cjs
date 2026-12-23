// The prepared preload supplies only exact snapshots named in bun_scripts.
// CallSite.getScriptId() binds a module that actually reached the marker.
const { createHash, randomUUID } = require('node:crypto');
const { pathToFileURL } = require('node:url');
const { join } = require('node:path');
const { writeFileSync } = require('node:fs');
const url = (path) => pathToFileURL(path).href;
const key = '__hunin_' + randomUUID();
const selected = new Map(inputs.modules.map((file, i) => [url(file.path), i]));
const maps = new Map(inputs.maps.map((file) => [url(file.path), file]));
const loaded = inputs.modules.map(() => ({ count: 0, markers: 0 }));

function mark(index) {
  const state = loaded[index];
  if (!state || ++state.markers !== 1) return;
  const prior = Object.getOwnPropertyDescriptor(Error, 'prepareStackTrace');
  if (!prior?.writable) return;
  try {
    Error.prepareStackTrace = (_, frames) => frames;
    const frame = new Error().stack[1];
    if (url(frame.getFileName()) !== url(inputs.modules[index].path) || frame.isEval()) return;
    const id = frame.getScriptId();
    if (Number.isSafeInteger(id) && id > 0) state.id = String(id);
  } finally {
    Error.prepareStackTrace = prior.value;
  }
}
Object.defineProperty(globalThis, key, { value: mark, configurable: true });
Bun.plugin({
  name: 'hunin-script-ids',
  setup({ onLoad }) {
    // Bun requires a result for every matching path. Exclude unrelated
    // modules in the hook itself so they keep the runtime's default loader.
    const exact = inputs.modules.map((file) => file.path.replace(/[.*+?^[\]{}()|\\]/g, '\\$&'));
    const filter = new RegExp('^(?:' + exact.join('|') + ')$');
    onLoad({ filter, namespace: 'file' }, ({ path }) => {
      const i = selected.get(url(path));
      if (i === undefined) throw Error('unexpected Bun module path');
      const file = inputs.modules[i];
      const state = loaded[i];
      state.count++;
      // A trailing sourceMappingURL stays last. All executable lines and
      // columns preceding our one added statement keep their positions.
      const code = file.source;
      const match = /(?:^|\n)[ \t]*\/\/# sourceMappingURL=(\S+)\s*$/.exec(code);
      const index = match ? match.index : code.length;
      const marker = '\n;try { globalThis[' + JSON.stringify(key) + '](' + i + ') } catch {}\n';
      const contents = code.slice(0, index) + marker + code.slice(index);
      state.instrumented = createHash('sha256').update(contents).digest('hex');
      if (match && !match[1].startsWith('data:')) {
        try {
          state.map = maps.get(new URL(match[1], url(path)).href);
        } catch { /* Invalid references leave the generated frame intact. */ }
      }
      return { contents, loader: /\.m?ts$/.test(path) ? 'ts' : 'js' };
    });
  },
});

process.once('exit', () => {
  delete globalThis[key];
  const scripts = [];
  const module_status = [];
  loaded.forEach((state, i) => {
    const { path, source, sha256 } = inputs.modules[i];
    const valid = state.id && state.count === 1 && state.markers === 1;
    module_status.push({
      path,
      sha256,
      loads: state.count,
      markers: state.markers,
      scriptId: valid ? state.id : null,
    });
    if (!valid) return;
    const binding = {
      scriptId: state.id,
      url: url(path),
      loader_file: path,
      source,
      sha256,
      input_sha256: sha256,
      instrumented_sha256: state.instrumented,
    };
    if (state.map) {
      binding.map = state.map.source;
      binding.map_sha256 = state.map.sha256;
    }
    scripts.push(binding);
  });
  const info = {
    runtime: 'bun',
    engine: 'javascriptcore',
    version: Bun.version,
    pid: process.pid,
    worker: 0,
    scripts,
    module_status,
  };
  try {
    writeFileSync(join(__dirname, 'bun-bindings.json'), JSON.stringify(info), { flag: 'wx' });
  } catch {
    // The collector reports missing bindings separately from the app exit.
  }
});
