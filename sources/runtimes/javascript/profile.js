// Appended to the Node and Deno preloads. Only match declared inputs, never
// follow a source URL supplied by a script or a map.
function scripts(session) {
  const selected = new Map(inputs.map(file => [pathToFileURL(file.path).href, file]));
  const records = [];
  let remaining = 4 * 1024 * 1024;
  let metadata = 2 * 1024 * 1024;
  let omitted = 0;
  session.on('Debugger.scriptParsed', ({params}) => {
    const {scriptId, url, executionContextId, startLine, startColumn, hash, sourceMapURL} = params;
    const file = selected.get(url);
    const cost = 300 + url.length * 4;
    if (cost > metadata || records.length >= 4096) {
      omitted++;
      return;
    }
    metadata -= cost;
    const script = {scriptId, url, executionContextId, startLine, startColumn, sha256:hash};
    records.push(script);
    if (!file || file.map) {
      script.reason = 'source not requested';
      return;
    }
    script.input_sha256 = file.sha256;
    const stripped = file.inline && file.inline.sha256 === hash;
    // Node's strip mode blanks type syntax without shifting code positions.
    // Accept its locations only after reproducing precisely what V8 parsed.
    let typescript = false;
    if (file.typescript && typeof require === 'function' && !sourceMapURL) {
      try {
        const code = require('node:module').stripTypeScriptTypes(file.typescript,
          {mode:'strip', sourceUrl:url});
        typescript = digest(file.typescript) === file.sha256 && digest(code) === hash;
      } catch {}
    }
    if (hash !== file.sha256 && !stripped && !typescript) {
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
      if (typescript) {
        script.typescript_file = file.path;
        return;
      }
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
  session.post('Debugger.enable', error => { if (error) omitted++; });
  return profile => {
    const seen = new Set(profile.nodes.map(node => node.callFrame.scriptId));
    const scripts = records.filter(s => s.input_sha256 || seen.has(s.scriptId));
    return {scripts, omitted_scripts:omitted};
  };
}

function digest(value) {
  return createHash('sha256').update(value).digest('hex');
}

function publish(profile, worker, runtime, pid, version, loaded) {
  const bytes = JSON.stringify(profile);
  const info = {pid, worker, runtime, version, engine:'v8', sha256:digest(bytes), ...loaded(profile)};
  writeFileSync(output(worker + '.cpuprofile'), bytes, {flag:'wx'});
  writeFileSync(output(worker + '.json'), JSON.stringify(info), {flag:'wx'});
}
