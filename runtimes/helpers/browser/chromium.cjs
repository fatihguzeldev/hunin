'use strict';

const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { pathToFileURL } = require('node:url');
const tools = require('./tools.cjs');
const { Rpc, workloadExpression, maxMessageBytes } = require('./rpc.cjs');

function chromiumEndpoint(filename) {
  let text;
  try {
    text = fs.readFileSync(filename, 'utf8');
  } catch (error) {
    if (['ENOENT', 'EBUSY'].includes(error.code)) return null;
    throw error;
  }
  const [port, route] = text.trim().split('\n');
  const prefix = '/devtools/browser/';
  if (!/^\d+$/.test(port) || !route?.startsWith(prefix) || route.length === prefix.length) {
    return null;
  }
  return `ws://127.0.0.1:${port}${route}`;
}

function launchOptions(profileDirectory, platform) {
  // this disposable, credential-free profile must never access the user's os secret store.
  const secretStore = platform === 'darwin'
    ? ['--use-mock-keychain']
    : platform === 'linux'
    ? ['--password-store=basic']
    : [];
  // fresh windows profiles otherwise probe a blank os password and can lock the user's account (chromium issue 541310282).
  const deviceAuthentication = platform === 'win32'
    ? ['--disable-features=AutofillAiWalletPrivatePasses']
    : [];
  const args = [
    '--headless=new',
    '--remote-debugging-port=0',
    `--user-data-dir=${profileDirectory}`,
    ...secretStore,
    ...deviceAuthentication,
    '--no-first-run',
    '--disable-popup-blocking',
    '--no-default-browser-check',
    '--disable-background-networking',
    '--disable-component-update',
    '--disable-sync',
    'about:blank',
  ];
  return { args, secretStore, deviceAuthentication };
}

function watchWorkers(rpc, sessions, sourceFailures, identityOnlyTargets) {
  const arming = [];
  const prepared = [];
  let phase = 'preparing';
  let overflow = false;
  async function startWorker(identity) {
    try {
      await rpc.call('Profiler.start', {}, identity.sessionId);
      identity.ready = true;
    } catch (error) {
      sourceFailures.push(`${identity.targetId}: ${String(error)}`);
    }
  }
  async function resume(identity, admitted) {
    try {
      await rpc.call('Runtime.runIfWaitingForDebugger', {}, identity.sessionId);
    } catch (error) {
      if (admitted) {
        sourceFailures.push(`resume ${identity.targetId}: ${String(error)}`);
      } else if (!sourceFailures.includes('could not resume an unprofiled worker')) {
        sourceFailures.push('could not resume an unprofiled worker');
      }
    }
  }
  rpc.attached = (target, parentSessionId) => {
    if (identityOnlyTargets.has(target.targetInfo.targetId)) return;
    const identity = {
      targetId: target.targetInfo.targetId,
      sessionId: target.sessionId,
      type: target.targetInfo.type,
      parentSessionId,
      targetInfo: target.targetInfo,
    };
    if (phase === 'stopped') {
      if (target.waitingForDebugger) return resume(identity, false);
      return;
    }
    if (sessions.length >= 128) {
      if (!overflow) sourceFailures.push('worker source budget exceeded');
      overflow = true;
      if (target.waitingForDebugger) return resume(identity, false);
      return;
    }
    sessions.push(identity);
    arming.push((async () => {
      try {
        await rpc.call('Runtime.enable', {}, identity.sessionId);
        identity.isolateId = (await rpc.call('Runtime.getIsolateId', {}, identity.sessionId)).id;
        await rpc.call('Debugger.enable', {}, identity.sessionId);
        await rpc.call('Profiler.enable', {}, identity.sessionId);
        await rpc.call('Profiler.setSamplingInterval', { interval: 1000 }, identity.sessionId);
        if (phase === 'preparing') prepared.push(identity);
        else if (phase === 'recording') await startWorker(identity);
        else sourceFailures.push(`${identity.targetId}: work ended during worker setup`);
      } catch (error) {
        sourceFailures.push(`${identity.targetId}: ${String(error)}`);
      } finally {
        await resume(identity, true);
      }
    })());
  };
  return {
    ready: () => Promise.all(arming),
    async start() {
      phase = 'recording';
      for (const identity of prepared) await startWorker(identity);
      await Promise.all(arming);
    },
    stop() {
      phase = 'stopped';
      return Promise.all(arming);
    },
  };
}

async function chromium(browser, workload, area, started = () => {}) {
  const remaining = tools.startupBudget();
  const profileDirectory = path.join(area, 'chrome-profile');
  fs.mkdirSync(profileDirectory);
  const { args, secretStore, deviceAuthentication } = launchOptions(
    profileDirectory,
    process.platform,
  );
  const child = tools.launch(browser, args, area);
  let rpc;
  try {
    const active = path.join(profileDirectory, 'DevToolsActivePort');
    const endpoint = await tools.until(
      () => chromiumEndpoint(active),
      child,
      'chromium diagnostic startup',
      remaining(),
    );
    rpc = await Rpc.connect(endpoint, remaining());
    const version = await rpc.call('Browser.getVersion', {}, undefined, remaining());
    const { targetId } = await rpc.call(
      'Target.createTarget',
      { url: 'about:blank' },
      undefined,
      remaining(),
    );
    const { sessionId } = await rpc.call(
      'Target.attachToTarget',
      { targetId, flatten: true },
      undefined,
      remaining(),
    );
    started();
    const sessions = [{ targetId, sessionId, type: 'page', selected: true }];
    const sourceFailures = [];
    const identityOnlyTargets = new Set();
    const workers = watchWorkers(rpc, sessions, sourceFailures, identityOnlyTargets);
    await rpc.call('Target.setAutoAttach', {
      autoAttach: true,
      waitForDebuggerOnStart: true,
      flatten: true,
    }, sessionId);
    await rpc.call('Page.enable', {}, sessionId);
    await rpc.call('Runtime.enable', {}, sessionId);
    sessions[0].isolateId = (await rpc.call('Runtime.getIsolateId', {}, sessionId)).id;
    await rpc.call('Debugger.enable', {}, sessionId);
    await rpc.call('Page.navigate', { url: pathToFileURL(workload).href }, sessionId);
    await tools.until(
      async () =>
        (await rpc.call('Runtime.evaluate', {
          expression: 'typeof globalThis.run === "function"',
          returnByValue: true,
        }, sessionId)).result.value,
      child,
      'prepared page initialization',
    );
    await rpc.call('Profiler.enable', {}, sessionId);
    await rpc.call('Profiler.setSamplingInterval', { interval: 1000 }, sessionId);
    await workers.ready();
    sessions[0].targetInfo = (await rpc.call('Target.getTargetInfo', { targetId })).targetInfo;
    const processes = (await rpc.call('SystemInfo.getProcessInfo')).processInfo;
    let expression;
    return {
      pid: child.child.pid,
      processes,
      targets: sessions,
      version,
      async start(input) {
        expression = workloadExpression(input);
        await workers.start();
        await rpc.call('Profiler.start', {}, sessionId);
        sessions[0].ready = true;
      },
      run() {
        return this.evaluate(expression);
      },
      async evaluate(expression) {
        const result = await rpc.call('Runtime.evaluate', {
          expression,
          awaitPromise: true,
          returnByValue: true,
        }, sessionId);
        if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
        return result.result.value;
      },
      async stop(save) {
        const pendingWorkers = workers.stop();
        const profiles = [];
        for (const identity of sessions) {
          // end the selected page immediately even if a worker is still attaching.
          if (!identity.selected) await pendingWorkers;
          if (!identity.ready) continue;
          try {
            const { profile } = await rpc.call('Profiler.stop', {}, identity.sessionId);
            // the inspector returns one atomic response per target.
            if (save) {
              const profileFile = `chromium-${profiles.length}.json`;
              save(profileFile, profile);
              profiles.push({ ...identity, profileFile, maxMessageBytes });
            } else {
              profiles.push({ ...identity, profile });
            }
          } catch (error) {
            sourceFailures.push(`${identity.targetId}: ${String(error)}`);
          }
        }
        const reportedTargets = (await rpc.call('Target.getTargets')).targetInfos;
        const contextObservers = [...sessions];
        // another page can share the profiled isolate; inspect its context identity without starting a second profiler.
        for (
          const info of reportedTargets.filter((info) =>
            info.type === 'page' && !sessions.some((s) => s.targetId === info.targetId)
          )
        ) {
          if (contextObservers.length >= 128) {
            sourceFailures.push('context identity observer budget exceeded');
            break;
          }
          try {
            identityOnlyTargets.add(info.targetId);
            const { sessionId: contextSessionId } = await rpc.call('Target.attachToTarget', {
              targetId: info.targetId,
              flatten: true,
            });
            await rpc.call('Runtime.enable', {}, contextSessionId);
            const { id: isolateId } = await rpc.call('Runtime.getIsolateId', {}, contextSessionId);
            await rpc.call('Debugger.enable', {}, contextSessionId);
            contextObservers.push({
              targetId: info.targetId,
              sessionId: contextSessionId,
              isolateId,
              targetInfo: info,
              diagnosticOnly: true,
            });
          } catch (error) {
            sourceFailures.push(`context identity ${info.targetId}: ${String(error)}`);
          }
        }
        const frameTrees = [];
        for (
          const observer of contextObservers.filter((observer) =>
            observer.targetInfo?.type === 'page'
          )
        ) {
          try {
            frameTrees.push({
              targetId: observer.targetId,
              sessionId: observer.sessionId,
              frameTree: (await rpc.call('Page.getFrameTree', {}, observer.sessionId)).frameTree,
            });
          } catch (error) {
            sourceFailures.push(`frame identity ${observer.targetId}: ${String(error)}`);
          }
        }
        const scripts = [];
        let scriptBytes = 0;
        for (
          const identity of rpc.scripts.filter((x) =>
            contextObservers.some((s) => s.sessionId === x.sessionId) &&
            (x.url.startsWith('file:') || x.url.startsWith('blob:'))
          )
        ) {
          try {
            const { scriptSource } = await rpc.call('Debugger.getScriptSource', {
              scriptId: identity.scriptId,
            }, identity.sessionId);
            if (Buffer.byteLength(scriptSource) > 512 * 1024) {
              throw new Error('executed script exceeds identity capture budget');
            }
            if (scriptBytes + Buffer.byteLength(scriptSource) > 4 * 1024 * 1024) {
              throw new Error('executed scripts exceed collection identity budget');
            }
            scriptBytes += Buffer.byteLength(scriptSource);
            const observer = contextObservers.find((s) => s.sessionId === identity.sessionId);
            scripts.push({
              ...identity,
              targetId: observer.targetId,
              isolateId: observer.isolateId,
              source: scriptSource,
              sha256: crypto.createHash('sha256').update(scriptSource).digest('hex'),
            });
          } catch (error) {
            sourceFailures.push(
              `script identity ${identity.sessionId}/${identity.scriptId}: ${String(error)}`,
            );
          }
        }
        return {
          kind: 'chromium',
          version,
          processes,
          profiles,
          scripts,
          sourceFailures,
          selectedTargetId: targetId,
          targets: sessions,
          reportedTargets,
          contextObservers,
          executionContexts: rpc.contexts,
          frameTrees,
          launch_configuration: {
            profile: 'fresh owned credential-free directory',
            secret_store: secretStore,
            device_authentication: deviceAuthentication,
          },
          scope:
            'per-target profile intervals include debugger transport and sequential stop skew; profiler target sessions may share an isolate with other pages; context projection requires captured isolate/script/execution-context identity; browser/renderer resources have broader process scope; stopped or unarmed workers are explicit source failures',
        };
      },
      async close() {
        const exited = child.child.exitCode !== null
          ? Promise.resolve()
          : new Promise((resolve) => child.child.once('exit', resolve));
        // chromium may exit before returning the Browser.close command response.
        const closing = rpc.call('Browser.close').catch(() => {});
        let timer;
        try {
          await Promise.race([
            exited,
            new Promise((resolve) => {
              timer = setTimeout(resolve, 2000);
            }),
          ]);
        } finally {
          clearTimeout(timer);
          rpc.close();
          await closing;
        }
        if (child.child.exitCode === null) child.child.kill();
        // only the owned diagnostic pipes remain; group/job cleanup belongs to the host backend.
        child.child.stdout.destroy();
        child.child.stderr.destroy();
        child.child.unref();
      },
    };
  } catch (error) {
    rpc?.close();
    tools.abortOwnedTool(child);
    throw error;
  }
}

module.exports = { chromium, chromiumEndpoint, launchOptions, watchWorkers };
