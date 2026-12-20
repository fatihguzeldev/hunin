'use strict';

const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { pathToFileURL } = require('node:url');
const tools = require('./tools.cjs');
const net = require('node:net');
const { execFileSync } = require('node:child_process');
const webdriver = require('./webdriver.cjs');

// apple ships the listener in the os or in a separately updated safari cryptex.
function isWebDriverService(executable) {
  const listener = fs.realpathSync(executable);
  const service =
    'WebDriver.framework/Versions/A/XPCServices/com.apple.WebDriver.HTTPService.xpc/Contents/MacOS/com.apple.WebDriver.HTTPService';
  for (
    const root of [
      '/System/Library/PrivateFrameworks',
      '/System/Cryptexes/App/System/Library/StagedFrameworks/Safari',
    ]
  ) {
    try {
      if (listener === fs.realpathSync(`${root}/${service}`)) return true;
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }
  return false;
}

function preparedScriptUrl(source, expected) {
  const bytes = fs.readFileSync(source);
  if (crypto.createHash('sha256').update(bytes).digest('hex') !== expected) {
    throw new Error('Safari prepared source binding changed');
  }
  // preserve parser order and the exact compiled bytes without a second file: read by webkit.
  return `data:text/javascript;charset=utf-8;base64,${bytes.toString('base64')}`;
}

async function safari(browser, driver, workload, area, started = () => {}) {
  const remaining = tools.startupBudget();
  if (process.platform !== 'darwin') throw new Error('Safari collection requires macOS');
  const config = JSON.parse(fs.readFileSync(process.env.HUNIN_SAFARI_SCRIPTS, 'utf8'));
  if (!Array.isArray(config) || config.length < 1 || config.length > 16) {
    throw new Error('Safari needs 1..16 explicitly prepared classic scripts');
  }
  for (const script of config) {
    for (const key of ['original', 'instrumented', 'binding']) {
      if (!path.isAbsolute(script[key])) throw new Error('Safari source paths must be absolute');
    }
    script.metadata = JSON.parse(fs.readFileSync(script.binding, 'utf8'));
    const hash = crypto.createHash('sha256').update(fs.readFileSync(script.original)).digest('hex');
    if (hash !== script.metadata.original_sha256) {
      throw new Error('Safari prepared source binding changed');
    }
    script.original_url = pathToFileURL(script.original).href;
    script.instrumented_url = preparedScriptUrl(
      script.instrumented,
      script.metadata.instrumented_sha256,
    );
  }
  const lease = net.createServer();
  await new Promise((resolve, reject) => {
    lease.once('error', reject);
    lease.listen(0, '127.0.0.1', resolve);
  });
  const port = lease.address().port;
  await new Promise((resolve, reject) => lease.close((error) => error ? reject(error) : resolve()));
  const child = tools.launch(driver, ['--port', String(port)], area);
  const base = `http://127.0.0.1:${port}`;
  let session;
  try {
    await tools.until(
      async () => {
        let status;
        try {
          status = await webdriver.jsonRequest(base, 'GET', '/status', undefined, remaining());
        } catch (error) {
          if (error.cause?.code === 'ECONNREFUSED') return false;
          throw error;
        }
        if (!status.ready) return false;
        child.check();
        // the temporary lease alone cannot prove which process won the bind.
        const listening = execFileSync('/usr/sbin/lsof', [
          '-nP',
          '-iTCP:' + port,
          '-sTCP:LISTEN',
          '-t',
        ], { timeout: 2000, maxBuffer: 65536 }).toString();
        const listeners = [...new Set(listening.trim().split(/\s+/))];
        if (listeners.length !== 1 || !/^\d+$/.test(listeners[0])) {
          throw new Error('ambiguous Safari driver listener');
        }
        const executable = execFileSync('/bin/ps', ['-p', listeners[0], '-o', 'comm='], {
          timeout: 2000,
          maxBuffer: 65536,
        }).toString().trim();
        if (!isWebDriverService(executable)) throw new Error('unexpected Safari driver listener');
        return true;
      },
      child,
      'owned Safari driver listener',
      remaining(),
    );
    session = await webdriver.jsonRequest(base, 'POST', '/session', {
      capabilities: { alwaysMatch: { browserName: 'safari' } },
    }, remaining());
    const route = `/session/${session.sessionId}`;
    const execute = (script, args = []) =>
      webdriver.jsonRequest(base, 'POST', route + '/execute/sync', { script, args });
    await webdriver.jsonRequest(base, 'POST', route + '/timeouts', {
      script: 10000,
      pageLoad: 10000,
    }, remaining());
    started();
    const html = fs.readFileSync(workload, 'utf8');
    if (Buffer.byteLength(html) > 1024 * 1024) {
      throw new Error('Safari prepared HTML exceeds budget');
    }
    await webdriver.jsonRequest(base, 'POST', route + '/url', { url: 'about:blank' });
    // prepare inertly and parse the validated page once in the fresh automation document.
    const preparedUrl = await execute(
      `
      const [html, originalUrl, scripts] = arguments;
      const doc = new DOMParser().parseFromString(html, 'text/html');
      const base = doc.createElement('base'); base.href = originalUrl; doc.head.prepend(base);
      const found = new Set();
      for (const element of doc.querySelectorAll('script')) {
        if (element.type && !['text/javascript','application/javascript'].includes(element.type)) throw new Error('Safari fallback supports classic scripts only');
        if (element.async || element.defer || !element.hasAttribute('src')) throw new Error('Safari fallback requires ordered external classic scripts');
        const url = new URL(element.getAttribute('src'), originalUrl).href;
        const script = scripts.find(s => s.original_url === url);
        if (!script || found.has(url)) throw new Error('every prepared script needs one distinct binding');
        found.add(url); element.src = script.instrumented_url;
      }
      if (found.size !== scripts.length) throw new Error('unused prepared script binding');
      if (location.href !== 'about:blank') throw new Error('expected a fresh Safari document');
      document.open();
      document.write('<!doctype html>\\n' + doc.documentElement.outerHTML);
      document.close();
      return location.href;
    `,
      [
        html,
        pathToFileURL(workload).href,
        config.map((s) => ({ original_url: s.original_url, instrumented_url: s.instrumented_url })),
      ],
    );
    await tools.until(
      () => execute('return document.readyState === "complete";'),
      child,
      'prepared Safari document',
    );
    const bindings = config.map((s) => ({
      transform_id: s.metadata.transform_id,
      instrumented_sha256: s.metadata.instrumented_sha256,
    }));
    await execute(
      'if(typeof globalThis.run!=="function" || !globalThis.__HuninObservation) throw new Error("prepared Safari source missing");',
    );
    const candidates = execFileSync('/bin/ps', ['-axo', 'pid=,comm='], {
      timeout: 2000,
      maxBuffer: 1024 * 1024,
    }).toString().split('\n').flatMap((line) => {
      const match = /^\s*(\d+)\s+(.+?)\s*$/.exec(line);
      if (!match) return [];
      try {
        return fs.realpathSync(match[2]) === fs.realpathSync(browser) ? [Number(match[1])] : [];
      } catch {
        return [];
      }
    });
    if (candidates.length !== 1) {
      throw new Error('Safari primary process identity is ambiguous or absent');
    }
    let sequence = 0, count = 0, file, acknowledged;
    const save = (events) => {
      if (file === undefined) {
        file = fs.openSync(path.join(area, 'safari.json'), 'wx', 0o600);
        fs.writeFileSync(file, '{"events":[');
      }
      if (!events.length) return;
      fs.writeFileSync(file, (count ? ',' : '') + JSON.stringify(events).slice(1, -1));
      count += events.length;
    };
    return {
      pid: candidates[0],
      processes: [{ id: candidates[0], type: 'shared Safari application', owned: false }],
      targets: [{ sessionId: session.sessionId, preparedUrl }],
      version: session.capabilities,
      async start(payload) {
        acknowledged = await execute(
          `const observer = globalThis.__HuninObservation;
          const ack = observer.start(arguments[0]);
          observer.launch(arguments[1]);
          return ack;`,
          [{ bindings, max_events: 100000 }, payload],
        );
      },
      async run() {
        for (;;) {
          const block = await execute('return globalThis.__HuninObservation.drain(arguments[0]);', [
            sequence,
          ]);
          if (block.sequence !== sequence + 1) throw new Error('out of order Safari events');
          save(block.events);
          sequence = block.sequence;
          if (block.completion) return block.completion;
          await new Promise((resolve) => setTimeout(resolve, 10));
        }
      },
      async stop() {
        const profile = await execute('return globalThis.__HuninObservation.stop(arguments[0]);', [
          sequence,
        ]);
        save(profile.events);
        delete profile.events;
        fs.writeFileSync(file, '],' + JSON.stringify({ ...profile, event_count: count }).slice(1));
        fs.fsyncSync(file);
        fs.closeSync(file);
        file = undefined;
        const scripts = config.map((script, index) => {
          const source = fs.readFileSync(script.instrumented, 'utf8');
          const hash = crypto.createHash('sha256').update(source).digest('hex');
          if (hash !== script.metadata.instrumented_sha256) {
            throw new Error('Safari prepared code changed during collection');
          }
          return {
            scriptId: `prepared-${index}`,
            url: script.original_url,
            source,
            sha256: hash,
            identity_origin:
              'owned transformed file hash before and after page load; script transform id acknowledged by installed hooks',
            binding: script.metadata,
          };
        });
        return {
          kind: 'safari',
          version: session.capabilities,
          profileFile: 'safari.json',
          scripts,
          acknowledged,
          scope:
            'compiler-inserted function body events in explicitly prepared classic scripts; shared browser resources are not page or call CPU',
        };
      },
      async close() {
        try {
          if (file !== undefined) fs.closeSync(file);
          await webdriver.jsonRequest(base, 'DELETE', route);
        } finally {
          tools.abortOwnedTool(child);
        }
      },
    };
  } catch (error) {
    await webdriver.discardSession(base, session);
    tools.abortOwnedTool(child);
    throw error;
  }
}

module.exports = { isWebDriverService, preparedScriptUrl, safari };
