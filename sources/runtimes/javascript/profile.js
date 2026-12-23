// Appended to the Node and Deno preloads. Only match declared inputs, never
// follow a source URL supplied by a script or a map.
function scripts(session) {
  const selected = new Map(inputs.map(file => [pathToFileURL(file.path).href, file]));
  const records = [];
  if (!selected.size) return records;
  let remaining = 4 * 1024 * 1024;
  session.on('Debugger.scriptParsed', ({params}) => {
    const {scriptId, url, executionContextId, startLine, startColumn, hash, sourceMapURL} = params;
    const file = selected.get(url);
    if (!file || file.map || records.length >= 1024) return;
    const script = {scriptId, url, executionContextId, startLine, startColumn, sha256:hash,
      input_sha256:file.sha256};
    records.push(script);
    const stripped = file.inline && file.inline.sha256 === hash;
    if (hash !== file.sha256 && !stripped) {
      script.reason = 'engine script differs from declared bytes';
      return;
    }
    if (file.bytes > remaining) {
      script.reason = 'script byte limit';
      return;
    }
    remaining -= file.bytes;
    session.post('Debugger.getScriptSource', {scriptId}, (error, response) => {
      if (error || !response?.scriptSource || hash !== digest(response.scriptSource)) return;
      script.source = response.scriptSource;
      if (stripped) {
        script.map = file.inline.map;
        script.map_sha256 = file.inline.map_sha256;
        return;
      }
      if (!sourceMapURL) {
        if (/\.[cm]?js$/i.test(file.path)) script.javascript_file = file.path;
        return;
      }
      if (sourceMapURL.startsWith('data:')) return;
      let entry;
      try { entry = selected.get(new URL(sourceMapURL, url).href); }
      catch { return; }
      if (entry?.map && entry.bytes <= remaining) {
        remaining -= entry.bytes;
        script.map = entry.map;
        script.map_sha256 = entry.sha256;
      }
    });
  });
  session.post('Debugger.enable', () => {});
  return records;
}

function digest(value) {
  return createHash('sha256').update(value).digest('hex');
}

function publish(profile, worker, runtime, pid, version, loaded) {
  const bytes = JSON.stringify(profile);
  const info = {pid, worker, runtime, version, engine:'v8', sha256:digest(bytes), scripts:loaded};
  writeFileSync(output(worker + '.cpuprofile'), bytes, {flag:'wx'});
  writeFileSync(output(worker + '.json'), JSON.stringify(info), {flag:'wx'});
}
