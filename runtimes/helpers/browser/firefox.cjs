'use strict';

const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { pathToFileURL } = require('node:url');
const tools = require('./tools.cjs');
const { Rpc, workloadExpression } = require('./rpc.cjs');
const webdriver = require('./webdriver.cjs');

function remoteValue(value, depth = 0) {
  if (depth > 32) throw new Error('browser result exceeds depth bound');
  switch (value.type) {
    case 'null':
      return null;
    case 'undefined':
      return null;
    case 'string':
    case 'number':
    case 'boolean':
      return value.value;
    case 'array':
      return (value.value || []).map((item) => remoteValue(item, depth + 1));
    case 'object':
      return Object.fromEntries(
        (value.value || []).map((
          [key, item],
        ) => [
          typeof key === 'string' ? key : remoteValue(key, depth + 1),
          remoteValue(item, depth + 1),
        ]),
      );
    default:
      throw new Error(`unsupported prepared result ${value.type}`);
  }
}

async function firefox(browser, driver, workload, area, started = () => {}) {
  const remaining = tools.startupBudget();
  const child = tools.launch(
    driver,
    ['--host', '127.0.0.1', '--port', '0', '--profile-root', area],
    area,
  );
  let base, session, rpc;
  try {
    const port = await tools.until(
      () => /Listening on 127\.0\.0\.1:(\d+)/.exec(child.diagnostics())?.[1],
      child,
      'owned firefox listener',
      remaining(),
    );
    base = `http://127.0.0.1:${port}`;
    await tools.until(
      async () => {
        try {
          return (await webdriver.jsonRequest(base, 'GET', '/status', undefined, remaining()))
            .ready;
        } catch {
          return false;
        }
      },
      child,
      'firefox driver startup',
      remaining(),
    );
    session = await webdriver.jsonRequest(base, 'POST', '/session', {
      capabilities: {
        alwaysMatch: {
          browserName: 'firefox',
          webSocketUrl: true,
          'moz:firefoxOptions': {
            binary: browser,
            args: ['-headless'],
            prefs: {
              'browser.download.dir': area,
              'browser.download.folderList': 2,
              'browser.download.useDownloadDir': true,
            },
          },
        },
      },
    }, remaining());
    const caps = session.capabilities;
    if (!fs.realpathSync(caps['moz:profile']).startsWith(fs.realpathSync(area) + path.sep)) {
      throw new Error('firefox profile escaped project area');
    }
    rpc = await Rpc.connect(caps.webSocketUrl, remaining());
    const { context } = await rpc.call(
      'browsingContext.create',
      { type: 'tab' },
      undefined,
      remaining(),
    );
    started();
    await rpc.call('moz:debugging.setDebuggerEnabled', { contexts: [context], enabled: true });
    await rpc.call('browsingContext.navigate', {
      context,
      url: pathToFileURL(workload).href,
      wait: 'complete',
    });
    const ready = await rpc.call('script.evaluate', {
      expression: 'typeof globalThis.run === "function"',
      target: { context },
      awaitPromise: true,
    });
    if (remoteValue(ready.result) !== true) {
      throw new Error('prepared page must expose globalThis.run');
    }
    let expression;
    return {
      pid: caps['moz:processID'],
      processes: [{ id: caps['moz:processID'], type: 'browser' }],
      targets: [{ context }],
      version: caps,
      async start(input) {
        expression = workloadExpression(input);
        await rpc.call('moz:profiler.start', { preset: 'web-developer', activeContext: context });
        if (!(await rpc.call('moz:profiler.isActive')).active) {
          throw new Error('firefox profiler did not acknowledge running');
        }
      },
      run() {
        return this.evaluate(expression);
      },
      async evaluate(expression) {
        const result = await rpc.call('script.evaluate', {
          expression,
          target: { context },
          awaitPromise: true,
          // one extra level for the timing envelope around the original result.
          serializationOptions: { maxObjectDepth: 17 },
        });
        if (result.type === 'exception') throw new Error(JSON.stringify(result.exceptionDetails));
        return remoteValue(result.result, -1);
      },
      async stop() {
        const { path: saved } = await rpc.call('moz:profiler.stop');
        if (
          !saved || !fs.realpathSync(saved).startsWith(fs.realpathSync(area) + path.sep) ||
          !fs.lstatSync(saved).isFile()
        ) throw new Error('firefox export is absent or outside project area');
        // keep the original export alive after webdriver removes its profile directory.
        const retained = path.join(area, 'gecko.json');
        try {
          fs.linkSync(saved, retained);
        } catch (error) {
          if (error.code === 'EEXIST') throw error;
          fs.copyFileSync(saved, retained, fs.constants.COPYFILE_EXCL);
        }
        const scripts = [];
        let scriptBytes = 0;
        const listed = await rpc.call('moz:debugging.listScripts', { context });
        if (!Array.isArray(listed.scripts) || listed.scripts.length > 4096) {
          throw new Error('firefox script identity budget exceeded');
        }
        for (
          const url of listed.scripts.filter((x) =>
            typeof x === 'string' && (x.startsWith('file:') || x.startsWith('blob:'))
          )
        ) {
          const { source } = await rpc.call('moz:debugging.getScriptSource', {
            context,
            scriptUrl: url,
          });
          if (typeof source !== 'string' || Buffer.byteLength(source) > 512 * 1024) {
            throw new Error('firefox script source exceeds budget');
          }
          scriptBytes += Buffer.byteLength(source);
          if (scriptBytes > 4 * 1024 * 1024) {
            throw new Error('firefox script collection exceeds budget');
          }
          scripts.push({
            scriptId: url,
            url,
            context,
            page_url: pathToFileURL(workload).href,
            source,
            sha256: crypto.createHash('sha256').update(source).digest('hex'),
            identity_origin: 'browser debugger returned bytes',
          });
        }
        const scopeBindings = {
          selectedContext: context,
          contexts: await rpc.call('browsingContext.getTree', {}),
          realms: await rpc.call('script.getRealms', {}),
        };
        return {
          kind: 'firefox',
          version: caps,
          profileFile: 'gecko.json',
          scripts,
          targets: [{ context }],
          scopeBindings,
          scope:
            'global profiler in fresh owned browser includes profiler acknowledgement and command transport; samples are not attributed to one tab by activeContext',
        };
      },
      async close() {
        rpc.close();
        try {
          await webdriver.jsonRequest(base, 'DELETE', `/session/${session.sessionId}`);
        } finally {
          tools.abortOwnedTool(child);
        }
      },
    };
  } catch (error) {
    rpc?.close();
    await webdriver.discardSession(base, session);
    tools.abortOwnedTool(child);
    throw new Error(`${error.stack || error}\nowned firefox diagnostics: ${child.diagnostics()}`);
  }
}

module.exports = { firefox };
